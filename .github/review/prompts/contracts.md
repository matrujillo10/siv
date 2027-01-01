Your concern: broken agreements between the change and the rest of the repository.

Find callers, tests, docs and copies that the change leaves inconsistent: changed signatures, defaults, CLI flags,
exit codes, JSON, SARIF or Fact IR fields, manifest keys and file formats without a matching update elsewhere,
vendored copies of `sdk/python` files that no longer match, and documentation or help text that states something the
code does not do. Also report a test that cannot fail for the behavior it claims to cover, and important new
behavior that no test reaches.
