import * as assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { explicitValue, withExplicitSettings } from '../pure/explicitSettings';

const PROPERTIES = [
  'lp.analysis.heuristics',
  'lp.analysis.bigMMinRatio',
  'lp.analysis.categories',
  'lp.solver.timeLimit',
  'lp.format.indent',
];

describe('withExplicitSettings', () => {
  const resolved = {
    analysis: { heuristics: true, bigMMinRatio: 2, categories: { structural: true } },
    solver: { timeLimit: 60 },
    format: { indent: 2 },
  };

  it('drops defaults from the file-backed sections and keeps the rest', () => {
    const result = withExplicitSettings(resolved, PROPERTIES, () => undefined);
    assert.deepEqual(result, { format: { indent: 2 } });
  });

  it('keeps what the user set, the most specific scope winning', () => {
    const inspected: Record<string, object> = {
      'analysis.bigMMinRatio': { globalValue: 4, workspaceValue: 6 },
      'analysis.heuristics': { globalValue: false },
      'solver.timeLimit': { workspaceFolderValue: 5, workspaceValue: 9 },
    };
    const result = withExplicitSettings(resolved, PROPERTIES, (key) => inspected[key]);
    assert.deepEqual(result, {
      format: { indent: 2 },
      analysis: { bigMMinRatio: 6, heuristics: false },
      solver: { timeLimit: 5 },
    });
  });

  it('passes a non-object through untouched', () => {
    assert.equal(withExplicitSettings(null, PROPERTIES, () => undefined), null);
    assert.deepEqual(withExplicitSettings([1], PROPERTIES, () => undefined), [1]);
  });

  it('treats an explicit false or zero as a value', () => {
    assert.equal(explicitValue({ globalValue: false }), false);
    assert.equal(explicitValue({ workspaceValue: 0 }), 0);
    assert.equal(explicitValue({}), undefined);
  });
});
