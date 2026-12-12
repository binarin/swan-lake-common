---
name: wrapup-session
description: End-of-session triage of what is still open or worth keeping from this session. Use when the user asks "anything else open / worth remembering in this session?", to wrap up, about loose ends, or whether anything needs a follow-up or should be dumped into docs. Not for handing off unfinished work or closing the tab.
---

The session's work is finished. The owner wants what still needs them, and
a durable home for everything worth keeping. Run this only when asked,
never unprompted. Handing off unfinished work is `hc-handoff`'s job;
closing the tab is `hc-close-tab`'s, and only when asked.

## Report only exceptions

Whatever you checked and found fine is never mentioned: landed or merged
work, clean checkouts, closed tickets, duplicate searches, already-tracked
items. Only what is not done, not verifiable, or needs a decision appears.

No cleanup and no cleanup report: landed swl workspaces, directories and
`/tmp` leftovers are harmless. If the owner says "cleanup X", remove only
what this session created; ask in one line about anything that looks like
another session's, and never remove it.

## Before reporting

1. Check live state, not your memory of it: sync the tracker, read the
   session's tickets, and `git fetch` and look at `origin/master`, not the
   local checkout (it may be stale, or the work landed from another host).
   Phrase anything you cannot verify as a question.
2. Before proposing a ticket, search the tracker: title words, the
   session's project subtree, tickets in progress. If one exists, propose
   a comment on it or widening it, or file the evidence quietly (below).
3. Read the conversation for friction, not only for leftover work: a
   question from the owner that shows confusion ("which one?", "didn't I
   …?"), the owner correcting you, a claim of yours that live state now
   contradicts, or two tools disagreeing. Each is a lead: find what misled
   (a tool's output, a doc, a stale checkout) and make that the item, with
   the outputs as evidence. A tool that told the owner something wrong
   outranks the session's own residue, and a wrong claim of yours is
   corrected first.

For command syntax follow the project's instructions and
`zz agent-hooks show-document overview` /
`swl agent-hooks show-document overview`.

## Done quietly

Start one async `delegate` subagent with the whole batch, together with the
visible report, on a cheap model picked at random each time from those this
agent has (e.g. `aperture-anthropic/glm-5.3`,
`aperture-completions/deepseek-v4-flash`, or a Sonnet-class model such as
`claude-sonnet-5-5`). If the launch fails on stale auth, a rate or usage
limit, or an unknown model, retry with another from the list; mention the
failure only if every model fails. Give it the project's tracker rules and
the traps below. The batch:

- evidence comments on existing tickets (e.g. a recurring tooling problem
  that already has a ticket);
- hygiene on tickets this session touched: stale brief, wrong dependency
  or parent, correction comments, closing tickets verifiably done;
- domain quirks and facts → a `notes` document on the session's main
  ticket; only a quirk implying new work becomes a proposed ticket;
- decisions you or a worker made on your own → a comment on the relevant
  ticket.

Without a subagent tool, make these writes yourself before the report.

Never mention the batch: no summary line, not even a count; the tracker's
history (`--actor-name agent`) is the audit trail. Only two things get one
line: a comment on a ticket that is in progress (`agnt`/`revw`), tagged
`needs_human`, or a direct child of the session's project, in the report;
and a failed write, when it fails. If the owner asks to close the window,
the close waits for the batch to finish.

## Visible report

Number items across groups, rank them, and omit empty groups:

1. **Needs you**: decisions; ADRs to accept; unverifiable state, as
   questions; a demo not run: a session ticket's brief has a demo and
   nothing in the conversation shows it ran (the owner asked to be guided
   through it, ran it, or reported the result). Name the ticket and the
   one command that starts it. If the landing check confirms everything
   landed, say nothing about landing.
2. **Proposed tickets**: deduplicated, each with a parent (usually the
   session's project) and a one-line why.
3. **Instruction and process changes**: AGENTS.md, skills, ADR drafts,
   with the exact text shown before anything is committed.
4. **Worth knowing**: at most about three learnings with no natural home.

End with exactly one closing question that names every proposed write by
number and default destination, so "yes", "file 1 and 3" or quoted
per-item verdicts all work and no offer drops silently.

If nothing qualifies, reply with one line, "Nothing open.", and no
question.

Never say "I'll keep it in mind": you remember nothing across sessions.
Every learning gets a durable home or is dropped.

## After the answer

- Approved writes go to a `delegate` subagent on a cheap model, as for the
  quiet batch (or you, without one).
  Report back only ticket ids and commit hashes. New tickets get a brief,
  a parent and relations, and are "not authorized" unless the owner said
  otherwise.
- "Implement now" for a code change: a ticket with the decisions in its
  brief, then an async `worker` subagent under the project's swl rules;
  review its diff, then report the MR link and any deviations from the
  brief.
- Anything needing the owner's judgment (grilling, AGENTS.md wording):
  `hc-handoff`.
- A few lines of docs: write them in this session.

## Known traps

- Print `.error` from every zz write; filtering the output to `.written`
  has hidden failures.
- There is no `zz untag`; use `zz tag ... --remove`.
- `--file -` is not stdin; write the text to a file first.
- Pull right before picking an ADR number; two sessions both took
  ADR-0007.
