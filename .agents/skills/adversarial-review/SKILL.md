---
name: adversarial-review
description: Challenge a proposal, plan, implementation or its docs against the acceptance scenarios. Use for explicit reviews, consequential changes and targeted rechecks after fixes.
---

# Challenge a claim

Work read-only. Prefer fresh context. Read the goal and scenarios first.
Predict a counterexample before reading the author's conclusion.

- **Advisory** covers proposals, plans, drafts or uncommitted changes. Judge only
  the requested scope. An advisory PASS cannot authorize flow.
- **Final** evaluates a clean committed candidate against every scenario. Verify
  HEAD matches the requested SHA. For the first commit compare against the empty
  tree (`git hash-object -t tree /dev/null`). Block on a dirty or stale candidate.

- **Plan** — Trace a difficult scenario through the tasks. Look for an omitted dependency,
  unresolved requirement or design choice that could invalidate the plan.
- **Code** — Check the full diff from the base, including staged, unstaged and new files.
  Exercise the real interface or a safe fixture. Verify that tests catch the failure.
- **Risk** — Try a repeat invocation, game restart, failed UI request or interrupted
  rollout as appropriate. Check permissions, isolation and recovery. Avoid live changes.
- **Docs** — Inspect commands first. Exercise safe examples only in disposable
  fixtures. For side effects use a safe preview or static inspection and report
  the gap. Never apply, publish, spend or destroy resources during review.
  Check affected docs for accuracy, coverage, one source per fact and clarity. Flag
  unintended personal information, credentials, internal hostnames and private
  infrastructure addresses. Examples use reserved names such as `example.com`.

Report scope, checks run and gaps. Give each finding an ID, location, trigger, expected
and observed behavior, impact and how to verify it. Separate risks from proven defects.

- **Block** for broken requirements, regressions, material safety risks or missing
  critical evidence. Keep optional improvements separate. No finding quota.
- **Pass** when evidence supports the scope and no blockers remain. Final PASS
  requires a clean commit, complete scenario coverage and an independent reviewer
  unless the owner explicitly authorized self-review.

End every review with this result, filled in:

```text
Scope: advisory or final
Verdict: PASS or BLOCK
Review: independent or self-review (state approval for final self-review)
Model: reviewing model or unknown
Commit: full candidate SHA for final, n/a for advisory
Blockers: count and IDs, or 0
Gaps: checks not run, or none
```

For review-only requests, stop here. During implementation, return blockers to the
writer for reproduction and the fix loop in AGENTS.md. On recheck, use the
prior result to revisit each blocker ID, adjacent behavior and the new commit.
Escalate remaining blockers with evidence. Never weaken a requirement to pass.
