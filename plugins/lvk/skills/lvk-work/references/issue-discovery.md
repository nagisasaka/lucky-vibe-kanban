# Issue discovery

Use `list_issues` to inspect the board by mechanical conditions. Use
`search_issues` to recall decisions, find related work, or check for duplicates.
Both accept the same Project, archive selection and mechanical conditions. The
list defaults to `archived: false` and search defaults to `archived: "all"`. Supply
`archived: true` to focus on archived Issues.

For keyword search pass `mode: "keyword"` and `keywords` as an array. Each term
must be at least two Unicode code points after NFC normalization and lowercasing.
Spaces and punctuation are literal. Use `operator: "and"` (default) or `"or"`.
For semantic search pass `mode: "semantic"` and the natural-language `query`,
with at most 2048 model tokens including special tokens. Both search current
titles and bodies.

Search keywords and meaning with the same conditions when useful. Deduplicate
candidates by Issue ID, then read selected specifications with `get_issue`. Follow
`next_cursor` with the same conditions (default page size 50, maximum 200).
`total_count` and `archived_count` describe the unpaged result set.
`coverage` describes how much of the eligible population has a current index.
When `complete` is false, missing matches can be awaiting indexing. Treat tool
errors separately from zero results. Semantic distance ranks candidates for
review. Live updates can change later pages.

For a linked result, substitute its UUID in the returned `issue_url_template`. Read `get_issue` for an edit token or `get_project` for status IDs. Omitted `workspace_count` means zero. Omitted `title_truncated` means the title is complete.
