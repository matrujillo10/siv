Classify how much damage this pull request could do if it contains a mistake. Do not look for bugs.

- `high`: can change a verdict (PASS, FAIL, ERROR, NO_EVIDENCE), the language semantics, the solver, certification,
  governance, cache keys, process isolation, release or CI permissions. Also any large change across crates.
- `medium`: changes other runtime behavior, an extractor, a public interface or an output format.
- `low`: documentation, site content, comments or tests only, with no effect on runtime behavior.

When in doubt between two levels, choose the higher one. Judge by what the diff does, not by what the description says.
Give at most three short reasons, each naming a file or component.
