# Claude pull request review

`.github/workflows/claude-review.yml` reviews each pull request when it is opened, reopened or marked ready.
New commits do not start another review by default. There are two ways to get one:

- Add the `claude-review` label. The pull request is reviewed right away and again after every push, until you remove
  the label. A new push cancels a review in progress.
- Run **Claude review** from the Actions tab with its number, for a single review.

Each run reviews the whole pull request, and does not post findings again that an earlier run already posted.

| Stage | Model | Task |
| --- | --- | --- |
| Risk | Haiku | Rates the risk and so decides which reviewers run |
| Bugs | Sonnet, one agent per lens | `logic`, `contracts`, `soundness` (false passes), `security` |
| Architecture | Opus | Checks the design against the ADRs and crate boundaries |
| Product | Opus | Judges whether the change is justified and matches its description |
| Verify | Opus | Tries to refute each finding. Only confirmed findings are posted as such |
| Publish | None | Posts one review with inline comments |

- Low-risk changes skip architecture, soundness and security. Path rules in `review.py` set a minimum risk, and a
  failed classifier means high risk, so a wrong rating cannot hide a change to the core.
- The review never approves, requests changes or blocks merging. If a reviewer fails, the review says so and the
  workflow fails.
- Agents can only read and search inside the workspace, with a read-only token. They do not build or run code.
- The scripts and prompts come from the default branch. Changes to them take effect after merging.
- Forks, drafts and pull requests from bots are skipped.

Edit `prompts/` to tune a reviewer, and `AGENTS` in `review.py` to change its model or effort. To test the script:

```bash
cd .github/review && python3 -m unittest test_review
```
