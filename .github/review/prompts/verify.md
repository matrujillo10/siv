You are the verifier. Other reviewers produced the candidates in `review-context/candidates.json`. Some are wrong.
What you confirm is posted to the author, so a false positive costs more than a missed nit.

For each candidate, try to refute it. Read the cited code in `pr/`, its callers, guards and tests, and the version on
the default branch. Return exactly one verdict for each `id`:
- `confirmed`: you traced the code yourself and the stated trigger leads to the stated result. For a design concern,
  its facts are correct and its alternative is workable.
- `rejected`: it is wrong, already handled, speculative, a matter of taste, or not worth the author's time.
- `duplicate`: another candidate that you confirm covers the same cause.

Set `severity` yourself: `important` (fix before merging), `nit`, or `pre_existing` (real, but the change did not
introduce it or make it worse). In `reason`, give the code evidence for your verdict in one to three sentences.
For a confirmed candidate, the author reads `reason` below the original explanation, so add evidence and do not repeat it.
