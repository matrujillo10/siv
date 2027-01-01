# Make the entry point visible to Go

A function such as `func TestQueue(t *testing.T)` in `helpers.go` can compile
and still be missing from the test list. Move it to `queue_test.go` in the
same package. Go ignores filenames starting with `_` or `.` during package
discovery. Check the package with `go test -list '^TestQueue$'` and run it
under the intended build tags.

If the function is a shared helper, give it a helper name such as
`CheckQueue` and keep a separately discoverable test that calls it.
Review callers before changing an exported function.

Each subject is a file-local declaration identified by path and function
name. The producer supplies a basename and whether the name matches the
signature's Go test convention. This rule cannot prove that a package
compiles, that its build constraints match or that the test actually ran.
