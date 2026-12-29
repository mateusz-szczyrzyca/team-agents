# Hostctl authentication and room audit protocol

`agent hostctl serve` exposes a private Unix socket to the host helper's fixed verbs. The host service authenticates each request before dispatch; the daemon independently authenticates any room-audit request. Caller-provided `from` text is never an identity claim.

## Host socket JSON

Each request and reply is one JSON object on one line. A request has a verb-specific payload and may include the optional top-level `token` field:

```json
{"verb":"status","from":"supervisor","token":"hostctl_<64 lowercase hexadecimal characters>"}
```

`token` is a credential, not an identity label. Host recovery credentials use the `hostctl_` prefix followed by exactly 64 lowercase hexadecimal characters. Supervisor credentials use their existing private token format; the service verifies them against current configured supervisor token files. Requests without `token` retain legacy compatibility only when the current `agents.toml` has no configured supervisors **and** `AGENTS_HOME/supervisors/` does not exist. Missing or invalid authentication, unreadable files and invalid authentication configuration fail closed. A missing `from` does not grant access, and a supplied `from` never chooses the identity.

Host request objects reject unknown fields. The verbs are `status`, `notify`, `restart` and `rebuild`; their existing verb-specific fields and defaults remain unchanged. For example, `restart` uses `mode` `wait` or `force` (default `wait`), while `notify` takes its bounded `title` and `text`. A successful wire reply retains the existing `{"outcome":"done|refused|failed","text":"…"}` shape. Existing tokenless request and reply data remain readable under the compatibility condition above; a new host service accepts both forms. An older service does not understand the new `token` field, so it rejects token-bearing requests.

The host service creates the persistent `AGENTS_HOME/hostctl.token` only after it has exclusively bound its socket. It is mode `0600`, outside supervisor mounts and sandbox paths. Host credentials have the form `hostctl_` plus 64 lowercase hexadecimal characters. Shared redaction recognizes and masks this form even before file creation and after credential rotation, so it is not necessary to register the credential first.

Human host clients read `AGENTS_HOME/hostctl.token` afresh for each `notify`, `restart` and `rebuild` call. This independent recovery authority lets them reach hostctl while the daemon is down. A human's `status` call asks the daemon directly on `agent.sock` and does not contact the host service or create a room action. Supervisor clients instead read `AGENT_SUPERVISOR_DIR/token` freshly on each call and authenticate as that configured supervisor; their `status` call goes through the host service and is audited. The automatic supervisor fallback explicitly uses its supervisor directory too; it does not fall back to caller-provided identity, the owner's credential or a run credential. All hostctl authentication/configuration loads fail closed.

## Daemon room-audit request

After authenticating a host request, the host service submits an owner-only structured room request. Its JSON representation is:

```json
{
  "action": "host_action",
  "supervisor": "alpha",
  "verb": "restart",
  "mode": "wait",
  "outcome": "done",
  "detail": null
}
```

- `supervisor` is the validated configured supervisor name established by credential verification, never copied from `from`.
- `verb` is exactly one of `status`, `notify`, `restart` or `rebuild`.
- `mode` is `null`, `wait` or `force`; it is `null` when the verb has no restart mode.
- `outcome` is the host operation's actual `done`, `refused` or `failed` result.
- `detail` is `null` or bounded room text (`RoomText`, at most 16 KiB). Sensitive text is redacted before it is retained.

The action tag, fields and enum values are strict: unknown fields and unknown enum values are rejected. This request is accepted only with the owner's authenticated daemon authority. Supervisor credentials, run credentials and anonymous requests cannot forge `host_action` or its audit identity. The host helper rereads the owner token after a restart before submitting the request. Existing room request variants and legacy room data remain compatible; adding `host_action` does not reinterpret or rewrite them.

For a verified supervisor identity, the audit records all four hostctl verbs, including read-only `status`, and keeps the actual refusal or failure outcome. The host recovery credential permits human host access but cannot create a supervisor attribution. If room persistence fails or the daemon is unavailable, the host helper logs the audit failure and preserves the host operation's actual result; auditing failure does not turn a completed host operation into a different result.

## Rollout

Upgrade and restart the host `agent-hostctl.service` first so it can create/read the recovery token and accept the token-aware request format. Then restart supervisor clients and containers so they read current credentials. Old tokenless clients fail once supervisors are configured, and older host services reject the new `token` field.
