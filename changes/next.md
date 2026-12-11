### Enhancements
- [agent] [agent-runtime] Debug bundles hide the owner's token from `control.token`. `agent debug` now stops with an error when `control.token` exists but cannot be read, or is larger than 4096 bytes.
