# @scp-dev/spec

The Swarm Communication Protocol specification, version 2. The wire protocol string is `scp/1`.

[SPEC.md](SPEC.md) is the source of truth for the wire format, addressing and semantics. It is rendered at [scp.dev/spec](https://scp.dev/spec).

[IMPLEMENTATION.md](IMPLEMENTATION.md) is non-normative: how the reference implementation does what the spec leaves to implementations (CLI verbs, MCP server, harness bindings, files, environment variables and timings). It is rendered at [scp.dev/docs/implementation](https://scp.dev/docs/implementation).

A change to the protocol updates SPEC.md and the code in the same PR. This package is private and not published.

See the [root README](https://github.com/scphq/scp#readme).

## License

[Apache-2.0](LICENSE).
