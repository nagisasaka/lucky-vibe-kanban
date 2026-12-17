# Issue discovery over MCP

The remote and stdio MCP servers expose two read-only tools. Both use the same
Project and filter semantics. Remote calls require `lvk:read` and access to the
Project. Stdio can infer `project_id` from a linked Workspace when omitted.

| Tool                                    | Purpose                                              | Default archive scope | Order                                              |
| --------------------------------------- | ---------------------------------------------------- | --------------------- | -------------------------------------------------- |
| `list_issues`                           | Inspect the board using mechanical conditions        | `false`               | Creation time descending, then Issue ID descending |
| `search_issues` with `mode: "keyword"`  | Find literal substrings of current titles and bodies | `"all"`               | Creation time descending, then Issue ID descending |
| `search_issues` with `mode: "semantic"` | Find related decisions and work by meaning           | `"all"`               | Cosine distance ascending, then Issue ID ascending |

`archived: false` selects unarchived Issues, `true` selects archived Issues, and
`"all"` selects both. Conditions combine with AND. Supported fields are
`simple_id` (case-insensitive exact match), `status` (UUID or case-insensitive
exact name), `priority` (`urgent`, `high`, `medium`, `low`), `parent_issue_id`,
`assignee_user_id`, `tag_id`, and `tag_name` (case-insensitive exact name).
When both tag fields are supplied, they must resolve to the same tag.
Archive scope is independent of the board's hidden-status settings.

Use `mode: "keyword"` with one or more `keywords`. Each term must contain at
least two Unicode code points after NFC normalization and lowercasing. A term
can contain literal spaces, punctuation, or text such as `廃止`, `DB`, and `t_i`.
Use `operator: "and"` (the default) to require every term, or `"or"` to require
at least one. The whole call fails if any term is empty or too short. Each term
must match continuously within one field. Fullwidth and halfwidth forms are
distinct.

Use `mode: "semantic"` with a nonempty `query` of at most 2048 model tokens
including special tokens. Results use the best cosine distance among an Issue's
indexed chunks. Every Issue with a complete current embedding in the filtered
population is eligible. Cosine distance measures proximity in the model's
embedding space. Inspect the Issue to decide whether it answers the question.

Use only `keywords` and optional `operator` with keyword mode, or only
`query` with semantic mode. For mechanical conditions alone, call
`list_issues`. Migrate the former list `search` argument to
`search_issues(mode="keyword", keywords=[...])`. Supply `archived: false` when
migrating a call intended to search the active board only.

## Results and pagination

The default page size is 50 and the maximum is 200. Repeat the same Project,
query, mode, and conditions with the returned `next_cursor` until `has_more`
is false. The page size can change. Paging reads live Issue and index state.
Restart from the first page if intervening edits or indexing changes matter.

Each page includes `total_count`, `archived_count`, and the effective
`archived` scope. Counts describe all matches before the cursor and limit.
Keyword totals count actual matches in the available FTS index. Semantic
totals count eligible Issues with current embeddings. List totals count every
Issue satisfying the mechanical conditions.

Both search modes include `coverage` with `total_issues` (the population after
mechanical conditions and archive scope), `indexed_issues` (Issues in that
population with a valid current index), and `complete`. A partial index can
yield zero matches. A complete index still leaves semantic relevance to the
caller. Invalid inputs, model failures, and temporary overload return tool
errors.

Issue summaries are in `items` for remote MCP and `issues` for stdio MCP.
Both contain IDs, titles, current metadata, and Issue links. Semantic results
also contain `distance`. Search covers the current title, body, acceptance criteria, and acceptance result. Call
`get_issue` to read the current body and acceptance criteria after finding a
candidate. Continue with `next_offset` and `page_revision` as
`expected_revision`. Pass the opaque `edit_token` from `get_issue` unchanged to
`update_issue`, `set_issue_acceptance_result`, or `create_issue_version`.
Only the current version is editable. Use `get_issue_version` for read-only
access and `section=acceptance_result` to read recorded evidence separately.
Record any required evaluation before creating a version. Creation freezes the
current version and copies the body and criteria of `source_version_id` into a
new current version with an empty result. If an edit conflicts, re-read the
current Issue and reconcile the intended change before retrying.

For an open-ended question, search keywords and meaning with the same mechanical
conditions and archive scope, combine and deduplicate candidates by Issue ID,
then read the strongest candidates with `get_issue`.
