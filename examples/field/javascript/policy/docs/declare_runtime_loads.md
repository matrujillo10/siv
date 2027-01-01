# Declare runtime packages

A literal CommonJS import in the published code must match a key in the package's
`dependencies` object. A developer machine can find a package that is missing
from a production install, for instance after running `npm ci --omit=dev`.

Check the call site and its package root. A load of `@example/math/add` needs a
declaration for `@example/math`. Move test-only calls out of runtime code or add
an appropriate production dependency. This example deliberately uses a strict
policy that excludes peer and optional dependencies.
