# Publish the landing page and documentation

[The Pages workflow](../.github/workflows/pages.yml) runs only on a manual
`workflow_dispatch` for the reviewed commit on `main`. A deployment replaces the
entire site, including any older source pages. Check the repository, clone
instructions and linked paths as a signed-out visitor before approving that
replacement. Review the rollback plan and the `github-pages` environment approvals.

## Review the package

The build checks the 44 files from `site/build.py --docs-only --check` against
[inventory.tsv](inventory.tsv), including paths, sizes, modes and hashes.
[stage.py](stage.py) checks the 107 destinations in the checked-out commit and
pins the 147 reviewed `blob/main` and `tree/main` links to its full SHA.
It creates a fresh `pages-docs-output` directory. The `verify` step compares
each file with the expected bytes. Inspect the result on a stable checkout
with one writer and keep it unchanged until upload.

Only `pages-docs-output` goes to Pages. Site CI also builds a full source
browser in `site/dist`. Keep that directory out of the upload.

If the preview changes, review the new inventory and update its SHA-256 in
`stage.py` and both workflow checks. If the [root README](../README.md) changes,
review it and update its SHA-256 in the deploy job. Regenerate the package
whenever the commit changes.

## Manual inputs

- `approved_sha` is the full 40-character commit SHA of the reviewed `main` tip.
- `inventory_sha256` is the SHA-256 of `pages/inventory.tsv` at that commit.
- Enter `PUBLIC-LINKS-CHECKED-REPLACE-WITH-DOCS44` for `confirm_scope` only after
  the anonymous checks and approval to replace the site.

The workflow grants no global permissions. The build reads repository contents.
The deploy job has `pages: write` and `id-token: write`. After any environment
approval wait it checks public repository metadata, the raw root README and
the current `main` tip. These checks supplement the signed-out browser review.
