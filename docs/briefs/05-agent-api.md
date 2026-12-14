# 05 – Agent API brief (MCP + CLI)

## Goal
An agent (Claude Code or Claude Desktop) can understand and edit the open
project while I watch the changes appear in the app.

## Transport
- Local axum server bound to 127.0.0.1 on a configurable port, with a random
  token written to `.vodsmith/api-token` (and required on every request).
- MCP server (Streamable HTTP and stdio) exposing the tools below.
- CLI subcommands map 1:1 onto the same operations, with `--json` output.

## Read tools (return compact summaries; paginate large results)
- `project_status`: duration, tracks, clip count, analysis job states.
- `timeline_summary`: clips per track with timeline ranges and labels.
- `transcript(range?)`: lines with timestamps; optionally only within a range.
- `events(kind?, range?)`: game log events.
- `suggested_cuts(min_confidence?)`: ranges with reasons.
- `find(query)`: search transcript text and event labels.

## Write tools (all go through EditCommands, author = agent)
- `propose_cuts(ranges, reason)`: adds SuggestedCuts for my review.
- `apply_cuts(ids | ranges)`: only when I've told the agent to apply.
- `split`, `ripple_delete`, `trim`, `move_clip`, `set_volume`, `add_marker`,
  `add_chapter`, `add_title(text, range, style)`.
- `set_metadata(title, description, tags)`: YouTube draft fields.
- `begin_group` / `end_group` to make multi-step agent edits one undo step.

## Rules
- Write tools validate ranges and return a short diff of what changed.
- Every response includes the project revision number; writes accept an
  optional `expected_revision` and fail on mismatch.
- The UI shows agent activity live and offers one-click undo of the last
  agent group.
