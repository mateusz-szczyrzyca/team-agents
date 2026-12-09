### New features

- [agent-core] The daemon and the dashboard can run as two rootless Podman containers from one image: the Quadlet units in `config/quadlet/` and `team-agents.target` start both with `systemctl --user enable --now team-agents.target`. The daemon mounts one `Volume=` per repository of `agents.toml`, takes its git token from a mounted Podman secret file, and the dashboard is reachable on `127.0.0.1:8787`.

### Enhancements

- [agent-core] A `full` sandbox no longer grants the whole of `/run`: it grants only its useful subdirectories (`/run/systemd`, `/run/resolvconf`, `/run/NetworkManager`, `/run/dbus`, `/run/lock`) and never `/run/secrets` or `/run/user`, so the git token the container installation mounts as a Podman secret stays unreadable to agents.
