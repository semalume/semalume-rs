# Agent code-intelligence integrations

Semalume exposes one lossless model over three agent-facing transports: MCP
(tools), LSP (editors), and SMP (native JSON-RPC snapshots and incremental
sessions). Structural queries return exact byte/line ranges and roles instead
of file text, which reduces context tokens and tool calls for code navigation.

## MCP (Claude Code, Cursor, and other MCP harnesses)

Configuration examples live in `examples/agent-configs/`:

- `claude-code.mcp.json` — copy the `mcpServers` block into a project
  `.mcp.json` (or `claude mcp add` equivalent) and replace `<artifacts>` with
  the compiled language artifact directory.
- `cursor.mcp.json` — the same `mcpServers` shape for `.cursor/mcp.json`.
- `vscode-settings.json` — editor settings pointing at `semalume-rs lsp
  --workspace <workspace>/semalume.workspace.json` and an example workspace
  manifest (use `semalume-rs lsp --workspace` for multi-language workspaces).

MCP tools: `tokenize`, `semantic_tokens`, `diagnostics`, `format`, `cst`,
`hover`, `stream` (`chunks` replay), plus the server arguments `--grammar`,
`--classification`, `--language`, `--lint`, `--model`, `--vocabulary`.

## LSP (VS Code and other LSP clients)

Start `semalume-rs lsp --grammar ... --classification ... --language <id>` or
`semalume-rs lsp --workspace semalume.workspace.json`. The server implements
LSP 3.18 plus capability-gated LSP 3.19 draft extensions (see
`docs/LSP-COMPATIBILITY.md`) and exposes:

- semantic tokens (full/delta/range) with deterministic role->legend mapping
- definition, declaration, references, rename, document/workspace symbols
- diagnostics (stream + declarative semantic-lint), hover, folding, selection,
  inlay hints, code actions/links/lenses, call hierarchy, inline completion
- `semalume/stream` for chunked streaming semantic-token updates

## SMP (native agent/CLI protocol)

`semalume-rs smp --grammar ... --classification ...` speaks newline-delimited
JSON-RPC 2.0 with `smp/open`, `smp/change`, `smp/stream`, `smp/semanticTokens`
(full/range/delta), `smp/definitions`/`smp/references`/`smp/rename`, workspace
symbols, `smp/cst`, `smp/diagnostics`, transactions (`smp/batch`), and
subscriptions. Use SMP when a harness wants incremental state and exact spans
without an editor protocol.

## Token-budget-aware context recipes

1. **Ask for spans first, then read only the range.** Use `workspaceSymbols` /
   `documentSymbols` -> `definition` / `references`; return ranges, then read
   only the exact slice instead of whole files.
2. **Use diagnostics as a budgeted lens.** `diagnostics` returns structured
   rule codes, severities, and exact offsets; feed only error-level findings
   back to the model.
3. **Prefer CST leaf queries over raw text.** `cst` with `query=leaves` or
   `nodeAt` yields capture, path, role, and span; summarize leaves instead of
   pasting large regions.
4. **Stream partial output.** `stream`/`smp/stream`/`semalume/stream` accept
   chunks and return compact update summaries plus semantic tokens; use the
   checkpoint JSON to resume across turns without resending the prefix.
5. **Structure indexes for cross-file questions.** Export SCIP/LSIF once
   (`semalume-rs index --format scip|lsif`) and query symbol tables instead of
   re-reading the repository.

## Adoption pattern

Agents use structural tools reliably only when the workflow mandates them:
expose the MCP tool names in the system prompt or tool description, ask for
definition/reference queries before file reads, and require exact spans in
answers. Keep a fallback grep path for repositories without loaded language
artifacts, and start with the priority languages that have compiled artifacts.

## Benchmark reproduction

`scripts/reproduce_agent_bench.sh [ARTIFACTS_DIR] [ITERATIONS]` runs
`examples/agent_bench.rs` over the committed corpus in
`benchmarks/agent-corpus/` and emits a `semalume.agent-benchmark` receipt
(`benchmarks/receipts/agent-code-intelligence.json`) measuring correctness,
context bytes/tokens, tool calls, and median latency against a grep-style
baseline.
