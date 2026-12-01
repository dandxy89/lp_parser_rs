import type { ProbeResult } from './protocol';
import { formatNumber } from './solutionView';

const dash = '\u2014';

const number = (value: number | undefined): string => (value === undefined ? dash : formatNumber(value));

/**
 * Markdown for a probe. What the solver measured and what a rule of thumb suggests are separate sections, and the
 * second says so: a weak bound is a reason to look at the big-M rows, not a finding about them.
 */
export function probeReport(fileName: string, result: ProbeResult): string {
  const lines = [`# MIP probe: ${fileName}`, '', '## Measured (read from the solver)', ''];
  if (result.presolve !== undefined) {
    const p = result.presolve;
    lines.push(
      p.infeasible
        ? '- Presolve: proved the model infeasible'
        : `- Presolve: ${p.rowsBefore} to ${p.rowsAfter} rows, ${p.colsBefore} to ${p.colsAfter} columns`,
    );
  }
  lines.push(
    `- LP relaxation: ${result.relaxationStatus}, root bound ${number(result.rootBound)}`,
    `- Root MIP solve: ${result.rootStatus}`,
    `- Bound after cuts: ${number(result.boundAfterCuts)}`,
    `- Incumbent: ${number(result.incumbent)}`,
    `- Gap after cuts: ${result.gapAfterCuts === undefined ? dash : `${formatNumber(result.gapAfterCuts * 100)}%`}`,
    `- Fractional integer columns at the LP relaxation: ${result.fractionalColumns} of ${result.integerColumns}`,
  );
  if (result.searchNodes !== undefined) {
    lines.push(`- Nodes searched past the root: ${result.searchNodes}`);
  }
  if (result.families.length > 0) {
    lines.push('', '### Fractional columns by name family', '', '| Family | Fractional | Of |', '| --- | ---: | ---: |');
    for (const family of result.families) {
      lines.push(`| \`${family.family.replace(/[`|]/g, "'")}\` | ${family.fractional} | ${family.total} |`);
    }
    if (result.familiesTruncated) {
      lines.push('', '(more families not shown)');
    }
  }
  lines.push('', '## Heuristic reading (rules of thumb, not findings)', '');
  if (result.verdicts.length === 0) {
    lines.push('Nothing stands out at the root.');
  }
  for (const verdict of result.verdicts) {
    lines.push(`- **${verdict.code}**: ${verdict.message}`);
  }
  for (const note of result.notes) {
    lines.push('', `> ${note}`);
  }
  return `${lines.join('\n')}\n`;
}
