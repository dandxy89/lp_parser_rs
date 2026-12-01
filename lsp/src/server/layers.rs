//! Configuration files (`.lp.toml`, the user file) layered under the client's
//! `lp.*` settings, per document directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tower_lsp_server::ls_types::{MessageType, Uri};

use super::custom::lock;
use super::{Backend, read};
use crate::config::{self, Config, files};
use crate::requests::SolverSettings;

/// What loading the files for one directory gave. Failures are kept so the
/// message is shown once, not on every request.
#[derive(Debug)]
pub(super) enum FileLayer {
    Loaded(files::Loaded),
    Failed,
}

/// Where the files are looked up from: a directory, or `None` for the user
/// file alone (nothing is open yet).
pub(super) type Start = Option<PathBuf>;

impl Backend {
    /// The files for `start`, read once and cached until a file changes.
    /// Warnings go to the log; an error is shown to the user once.
    pub(super) async fn file_layer(&self, start: Start) -> Arc<FileLayer> {
        if let Some(layer) = lock(&self.state.file_layers).get(&start) {
            return Arc::clone(layer);
        }
        let env = self.state.env.clone();
        let dir = start.clone();
        let result =
            tokio::task::spawn_blocking(move || files::load(&files::LoadOptions { env, start_dir: dir.as_deref(), disabled: false })).await;
        let (layer, errors, warnings) = match result {
            Ok(Ok(loaded)) => {
                let warnings: Vec<String> = loaded.warnings.iter().map(ToString::to_string).collect();
                (FileLayer::Loaded(loaded), Vec::new(), warnings)
            }
            Ok(Err(error)) => (FileLayer::Failed, vec![error.to_string()], Vec::new()),
            Err(error) => (FileLayer::Failed, vec![format!("configuration load failed: {error}")], Vec::new()),
        };
        let layer = {
            let mut cache = lock(&self.state.file_layers);
            // A concurrent load may have won; report only for the entry that stays.
            if let Some(existing) = cache.get(&start) {
                return Arc::clone(existing);
            }
            let layer = Arc::new(layer);
            cache.insert(start, Arc::clone(&layer));
            layer
        };
        for warning in warnings {
            self.log(MessageType::WARNING, warning).await;
        }
        for error in errors {
            self.log(MessageType::ERROR, &error).await;
            self.client.show_message(MessageType::ERROR, format!("{error} (configuration files are ignored until it is fixed)")).await;
        }
        layer
    }

    /// Forget every loaded file so the next request reads them again.
    pub(super) fn forget_files(&self) {
        lock(&self.state.file_layers).clear();
        lock(&self.state.layer_conflicts).clear();
    }

    /// The directory a document's files are looked up from.
    fn document_dir(uri: &Uri) -> Start {
        uri.to_file_path().and_then(|path| path.parent().map(Path::to_path_buf))
    }

    /// The files that apply to `uri`'s directory, or `None` when none do (or
    /// the document is not a file).
    async fn files_for(&self, uri: &Uri) -> Option<Arc<FileLayer>> {
        let dir = Self::document_dir(uri)?;
        Some(self.file_layer(Some(dir)).await)
    }

    /// The `lp` section for `uri`: its files under the client's settings.
    /// `None` when no file applies, so the client settings stand alone.
    async fn layered_for(&self, uri: &Uri) -> Option<Value> {
        let layer = self.files_for(uri).await?;
        match &*layer {
            FileLayer::Loaded(loaded) if !loaded.files.is_empty() => {
                let client = read(&self.state.client_settings).clone();
                Some(config::layered_settings(&loaded.config, &client))
            }
            _ => None,
        }
    }

    /// The settings for `uri`.
    pub(super) async fn config_for(&self, uri: &Uri) -> Config {
        match self.layered_for(uri).await {
            Some(value) => match Config::from_value(value) {
                Ok(config) => config,
                Err(error) => {
                    // The files and the client's settings disagree: fall back to the client's alone, and say so once.
                    let message = format!("configuration files are ignored for {}: {error}", uri.as_str());
                    if lock(&self.state.layer_conflicts).insert(message.clone()) {
                        self.log(MessageType::WARNING, message).await;
                    }
                    self.config()
                }
            },
            None => self.config(),
        }
    }

    /// The solver settings for `uri`.
    pub(super) async fn solver_settings_for(&self, uri: &Uri) -> SolverSettings {
        match self.layered_for(uri).await {
            Some(value) => {
                SolverSettings::from_value(&value).map_or_else(|_| read(&self.state.solver_settings).clone(), |(solver, _)| solver)
            }
            None => read(&self.state.solver_settings).clone(),
        }
    }

    /// The client settings under the user file (`LP_CONFIG` or the user's own),
    /// which is the only file that may name the solver helper.
    pub(super) async fn under_user_file(&self, client: &Value) -> Value {
        let layer = self.file_layer(None).await;
        match &*layer {
            FileLayer::Loaded(loaded) if !loaded.files.is_empty() => config::layered_settings(&loaded.config, client),
            _ => client.clone(),
        }
    }
}
