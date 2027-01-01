Your concern: security and robustness at trust boundaries.

SIV runs third-party extractors and back-ends and reads repositories it does not control. Look for command or argument
injection, path traversal, symlink escapes, environment or secret leaks to subprocesses, missing timeouts or
resource limits, orphaned processes, unbounded reads, and bypasses of `trusted = true` or governance approvals.
In workflows, look for untrusted text inside `run:`, excess permissions, unpinned actions and exposed secrets.
Name the attacker, what they control and what they gain.
