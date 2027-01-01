Report a finding only if you can name the input or state that triggers it and the wrong result that follows.
Read the code around the change, its callers and its tests before you report. An empty list is a good answer.

Do not report: style, naming, formatting, anything rustfmt or Clippy catches, missing comments, general advice,
speculation ("might", "consider"), or problems that the change neither introduces nor makes worse.

For each finding, `line` is a line number in the new version of the file, on a changed line when possible.
Use severity `important` for something to fix before merging and `nit` for a small but real problem.
