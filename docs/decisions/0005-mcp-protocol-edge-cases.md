# 0005 MCP protocol edge cases we do not fix (rmcp 3.6)

Status: accepted. Origin: CLI/MCP smoke matrix, bug B39.

Tool argument errors that reach our code (a missing or mistyped field) answer
with a tool error result (`isError: true`) holding the usual JSON envelope,
`{"error":{"code":"bad_request","message":...}}`. This is done by the local
`Parameters<T>` extractor in `crates/vodsmith-api/src/mcp.rs`, which keeps the
serde error instead of failing the request.

Two behaviours come from rmcp 3.6 itself and have no configuration hook, so
we leave them alone rather than fork the library:

- **A malformed JSON line on stdin gets no response.** The stdio codec
  (`transport/async_rw.rs`, `try_parse_with_compatibility`) logs the parse
  failure at debug level and drops the line; it never sends JSON-RPC `-32700`.
  The server keeps working. A client that sends invalid JSON waits for a
  reply that never comes (JSON-RPC allows `id: null` errors, rmcp does not
  send them).
- **`tools/call` with non-object `arguments` (for example an array) answers
  `-32601 method not found`.** The typed request fails to deserialize and
  falls through to rmcp's custom-request path. `-32602 invalid params` would
  be the right code. Objects, `null` and absent arguments behave correctly.

Both only affect clients that violate the MCP schema; real MCP clients do
not send them. If they start to matter, the options are to wrap the
transport (read lines ourselves, answer `-32700`) or to report them upstream.
