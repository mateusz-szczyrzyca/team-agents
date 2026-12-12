### Enhancements
- [agent-core] The checks before review now also stop a test that ends the process itself, tests hidden by a `cfg` on their module, and a new or changed build script, unless the PR names them and why.
- [agent] The team gets the text of each of these three checks when the round goes back to it.
- [agent-runtime] The checks before review read the `Cargo.toml` files of a round as well, so a new `[build-dependencies]` section or `proc-macro = true` in one is stopped unless the PR names it.
