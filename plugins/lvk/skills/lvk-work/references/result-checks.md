# Check results when asked

Use `list_runs` to select a Run, then read its `get_run` result;
choose `input`, `goal` or `final_response` and follow its revision pages. A finished turn is not proof that
all requirements or tests passed.

For an independent re-review, use `query_repository` with explicit reviewed/new
full SHAs and `comparison:"direct"` to exclude current dirty changes. Use
`comparison:"merge_base"` only when intended; merge commits require explicit
parent selection when no base is provided. Follow cursors and check exclusions.
For current changes use a Workspace target and `comparison:"workspace_target"`; omit path for a listing or statistics and select a path for patch pages.
Use `query_repository` with explicit Project/repository and target. `operation.kind=list` discovers paths, `grep` searches, and `read` accepts either the existing single path/start_line/end_line or 1–8 `ranges` (200 lines each, 64 KiB item budget). Check each item status and content revision, complete/exclusions/stop_reason, and follow list/grep cursors. Workspace targets are live and may include index/worktree/untracked data; commit targets are immutable. Retired Workspace file tool revisions/cursors are not interchangeable with query_repository revisions/cursors.
Binary, oversized or unreadable content is not an empty diff. Renames are shown
as separate source/destination paths. Read checkout Wiki pages with
`query_repository` and the path under `openwiki/`. Use `get_wiki_status` for the current source HEAD and Wiki presence
and `get_run(section="wiki_result")` for a maintenance Run’s publication evidence.

Use `list_merge_statuses` filtered by Project, Issue, Workspace or repository. Counts refer to
local target refs without fetching. `included` records target-history evidence
for the observed source with no observed worktree changes; it is not proof of
tests, remote publication or Wiki completion. Unknown is not a clean result.

Use `list_auto_merges` and `get_auto_merge` for Auto-merge results. Read the
`summary`, `sources` or `validation` section as needed. Separate execution
status, verification outcomes/exceptions, target publication and current Wiki
receipts. Missing, skipped, incomplete or unknown checks are not passes. A
partial publication is not whole-operation success. Report unresolved states and
the returned LVK link without filling gaps from the conversation's memory.

Issue update priority: omitted or null preserves the current priority. Use `priority:"medium"` explicitly to reset; create defaults to medium. Parent null preserves the parent; only `clear_parent:true` detaches it.
