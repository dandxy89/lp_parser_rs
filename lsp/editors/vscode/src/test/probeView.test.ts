import * as assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { probeReport } from '../pure/probeView';
import { ProbeResult } from '../pure/protocol';

const base: ProbeResult = {
  version: 1,
  solver: { name: 'HiGHS', version: '1.11.0' },
  relaxationStatus: 'Optimal',
  rootBound: 545.59,
  rootStatus: 'ReachedSolutionLimit',
  boundAfterCuts: 1311.8,
  incumbent: 1535,
  gapAfterCuts: 0.145,
  integerColumns: 10,
  fractionalColumns: 7,
  families: [{ family: 'y', fractional: 7, total: 10 }],
  familiesTruncated: false,
  verdicts: [{ code: 'weakBound', message: 'the root gap is 14.5% after cuts' }],
  notes: [],
};

describe('probeReport', () => {
  it('keeps measured figures and heuristic readings in separate, labelled sections', () => {
    const text = probeReport('m.lp', base);
    const measured = text.indexOf('## Measured (read from the solver)');
    const heuristic = text.indexOf('## Heuristic reading (rules of thumb, not findings)');
    assert.ok(measured >= 0 && heuristic > measured, text);
    assert.ok(text.slice(measured, heuristic).includes('root bound 545.59'), text);
    assert.ok(text.slice(measured, heuristic).includes('| `y` | 7 | 10 |'), text);
    assert.ok(text.slice(heuristic).includes('**weakBound**: the root gap is 14.5% after cuts'), text);
  });

  it('shows a dash for a figure the solver did not produce', () => {
    const text = probeReport('m.lp', { ...base, incumbent: undefined, verdicts: [] });
    assert.ok(text.includes('- Incumbent: \u2014'), text);
    assert.ok(text.includes('Nothing stands out at the root.'), text);
  });

  it('cannot break out of a table cell through a family name', () => {
    const text = probeReport('m.lp', { ...base, families: [{ family: 'a|b`c', fractional: 1, total: 1 }] });
    assert.ok(text.includes("| `a'b'c` | 1 | 1 |"), text);
  });
});
