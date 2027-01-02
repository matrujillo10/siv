# Give each component its own test and story

For `app/widgets/Tile.tsx`, put `Tile.test.tsx` and `Tile.stories.tsx` in
the same directory. A test for `Tile/index.tsx` belongs to a different
component. The [integration case](../../siv/integration/misrouted.toml)
also checks that an identically named story in an archive cannot satisfy
the obligation.

The [path extractor](../../ui/extract.py) classifies filenames. The
[binder](../../siv/binder.siv) separates components, tests and stories.
The [rules](../rules/companions.siv) join them by full stem. Scope this
to component directories. A utility TSX file would be counted as a component.

Only the test rule allows a baseline. Review the identity before accepting
old debt. Remove that entry once a real test exists. The separate exception
for the print layout has no effect on tests.

An empty file satisfies this example. Keep test discovery and execution in CI,
and use the story renderer to check variants. Story contents are outside this model.

Adapt the key to your layout. For example, Radix keeps the
[component](https://github.com/radix-ui/primitives/blob/c86dc05ec93f24ef1a1475d551124abd7335365a/packages/react/accordion/src/accordion.tsx)
and its [story](https://github.com/radix-ui/primitives/blob/c86dc05ec93f24ef1a1475d551124abd7335365a/apps/storybook/stories/accordion.stories.tsx#L1-L14)
in different directories. In a filenames-only trial with Accordion and Dialog,
the sibling convention reported both missing. Mapping the designated story
directory to the matching component key cleared both. Moving Dialog's story
into an unrelated archive then flagged Dialog alone.
