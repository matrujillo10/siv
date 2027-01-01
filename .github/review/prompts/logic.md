Your concern: logic errors in the changed code.

Trace each changed function with ordinary, empty, boundary and malformed inputs. Look for inverted or incomplete
conditions, off-by-one errors, wrong operators, lost or swallowed errors, panics on reachable input (`unwrap`,
indexing, slicing inside a UTF-8 character), overflow, wrong ordering, nondeterministic iteration and leaked state.
