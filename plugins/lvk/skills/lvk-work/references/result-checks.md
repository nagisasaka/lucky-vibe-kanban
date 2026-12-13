# Check results when asked

Use `get_run_result` with the Run ID for the saved plan or final response.
Use `list_runs` if you need to find the ID. Use `get_run` for status, `input` or `goal`.
For text pages, pass `next_offset` as `offset` and `revision` as `expected_revision`. A finished turn is not proof that
all requirements or tests passed.

For an independent re-review over remote MCP, use `query_repository` with explicit reviewed/new
full SHAs and `comparison:"direct"` to exclude current dirty changes. Use
`comparison:"merge_base"` only when intended; merge commits require explicit
parent selection when no base is provided. Follow cursors and check exclusions.
For current changes use a Workspace target and `comparison:"workspace_target"`; omit path for a listing or statistics and select a path for patch pages.
On remote MCP, use `query_repository` with explicit Project/repository and target. `operation.kind=list` discovers paths, `grep` searches, and `read` accepts either path/start_line/end_line or ordered `ranges`. The response budget is approximately 64 KiB. In a stdio Workspace, use native file reads, `rg`, and Git for permitted sources. Check each item status and content revision, complete/exclusions/stop_reason, and follow list/grep cursors. Workspace targets are live and may include index/worktree/untracked data; commit targets are immutable. Retired Workspace file tool revisions/cursors are not interchangeable with query_repository revisions/cursors.
Binary, oversized or unreadable content is not an empty diff. Renames are shown
as separate source/destination paths. For checkout Wiki pages, use the path under
`openwiki/` with `query_repository` on remote MCP or a native read in stdio.
Use `get_wiki_status` for the current source HEAD and Wiki presence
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
