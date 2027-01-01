# Break a dependency cycle

Suppose the command-line tool depends on the service and the service uses
the API. Adding the command-line tool as a dependency of the API creates
a loop. None of these projects can build first. Move the shared interface
to the API and let the tool provide its implementation. For shared test
helpers, extract a fourth module that can build before its consumers.

The rule reports each dependency declaration on a loop. Start with the
changed declaration, follow its matching group, artifact and version to
the target project, then follow the next local dependency until the path
returns to the start. A caller that merely depends on the loop stays clear.

Check the selected POMs and the resolved Maven dependency tree before
drawing conclusions about a build. The rule only sees edges supplied
by the extractor. Missing versions, profiles, plugins, managed dependencies
and other omitted inputs can hide a return path.

The [Cargo version](../../../rust-cycles/README.md) uses this same rule.
Follow the path in the manifest to the next local crate. Whether one
declaration can affect build order depends on the build system. A test
dependency can close a Maven cycle while Cargo allows cycles through
development dependencies.
