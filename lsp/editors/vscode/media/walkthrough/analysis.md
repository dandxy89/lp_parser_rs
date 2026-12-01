# Review the diagnostics

The Analysis view groups the server's findings by category (structural, numerical, mathematical, performance and solver), then by code.

- Click a finding to jump to the line it refers to.
- The count beside each group shows how many findings it holds.
- Solver findings, such as members of an infeasible core, carry a certainty.

For a mixed-integer model, the performance group opens with the MIP structure (integer variables and row classes), followed by big-M, link and domain findings. A loose big-M offers a *Tighten M* quick fix. These findings say what is loose, not what is costing you time; *LP: Probe MIP Root* measures the root.

Fixing structural findings first usually clears many of the others.
