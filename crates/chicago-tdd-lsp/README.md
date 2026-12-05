# Chicago TDD LSP Server

Language Server Protocol (LSP) server for Chicago TDD Tools.

## Purpose

Enforces Chicago TDD Tools best practices, such as ensuring that `chicago-tdd-tools` is always a dev-dependency and never a production dependency.

## Features

- **Dependency Validation**: Checks `Cargo.toml` and reports CTDD-DEV-001 when
  `chicago-tdd-tools` is declared outside dev-dependencies: `[dependencies]`,
  `[workspace.dependencies]`, `[target.'cfg(..)'.dependencies]`, dotted tables, dotted
  keys, and `package = "chicago-tdd-tools"` renames.
- **Extended feature**: hover with law text, and a quickfix that removes the declaration
  (re-add it under `[dev-dependencies]`).

There is no AAA pattern analysis; this server only guards the dependency law.

## Installation

```bash
cargo install chicago-tdd-lsp
```

## License

MIT
