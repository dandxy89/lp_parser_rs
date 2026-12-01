/**
 * The values a user actually set, as opposed to the ones VS Code fills in from
 * `package.json` defaults. The server layers `.lp.toml` files under the
 * client's settings, so a default sent as if it were a choice would silently
 * override the file.
 */

/** The shape of `WorkspaceConfiguration.inspect` that matters here. */
export interface Inspected {
  globalValue?: unknown;
  workspaceValue?: unknown;
  workspaceFolderValue?: unknown;
}

/** Sections the configuration files can set; everything else is passed through as VS Code resolves it. */
export const FILE_BACKED_SECTIONS = ['analysis', 'solver'] as const;

/** The explicit value of one setting: the most specific scope that sets it. */
export function explicitValue(inspected: Inspected | undefined): unknown {
  return inspected?.workspaceFolderValue ?? inspected?.workspaceValue ?? inspected?.globalValue;
}

/**
 * Replace the file-backed sections of an `lp` settings object with only the
 * settings the user set.
 *
 * @param resolved The `lp` section as VS Code resolved it (defaults included).
 * @param properties Every setting key from `package.json`, e.g. `lp.analysis.heuristics`.
 * @param inspect Looks up one key relative to `lp`, e.g. `analysis.heuristics`.
 */
export function withExplicitSettings(
  resolved: unknown,
  properties: Iterable<string>,
  inspect: (key: string) => Inspected | undefined,
): unknown {
  if (typeof resolved !== 'object' || resolved === null || Array.isArray(resolved)) {
    return resolved;
  }
  const result: Record<string, unknown> = { ...(resolved as Record<string, unknown>) };
  for (const section of FILE_BACKED_SECTIONS) {
    delete result[section];
  }
  for (const property of properties) {
    const parts = property.split('.');
    const [root, section, ...rest] = parts;
    if (root !== 'lp' || section === undefined || rest.length === 0) {
      continue;
    }
    if (!(FILE_BACKED_SECTIONS as readonly string[]).includes(section)) {
      continue;
    }
    const value = explicitValue(inspect(parts.slice(1).join('.')));
    if (value === undefined) {
      continue;
    }
    const target = (result[section] ??= {}) as Record<string, unknown>;
    let node = target;
    for (const key of rest.slice(0, -1)) {
      node = (node[key] ??= {}) as Record<string, unknown>;
    }
    node[rest[rest.length - 1]] = value;
  }
  return result;
}
