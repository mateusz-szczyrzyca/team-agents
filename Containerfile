# syntax=docker/dockerfile:1
ARG BASE_IMAGE=docker.io/library/ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
ARG RUST_VERSION=1.99.1
ARG RUSTUP_VERSION=1.29.3
ARG RUSTUP_SHA256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
ARG GO_VERSION=1.27.5
ARG GO_SHA256=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91
ARG NODE_VERSION=22.22.1
ARG NODE_SHA256=9a6bc82f9b491279147219f6a18add1e18424dce90d41d2a5fcd69d4924ba3aa
ARG CLAUDE_VERSION=2.1.334
ARG CLAUDE_SHA256=38f89b5acce0c658cd0145adb53b27bcd26fa046f068d858f2df98c9f0467b05
ARG CODEX_VERSION=0.166.0
ARG CODEX_SHA256=a0bf572d2f93f056c6712a6da348e96078dc84f3885fd7be67807ef389cb3978
# Codex CLI 0.166+ starts two helper binaries from the directory of `codex`; they ship as tarballs of their own.
ARG CODEX_CODE_MODE_HOST_SHA256=7588334fd47bc4003d970b70dfd4d1e4578491b1e9baa72976a4c2d7e97590da
ARG CODEX_EXEC_SERVER_SHA256=16f698d576fcd1d94e5e38b5c6ce48168afad1d95737b1eb2d84b3f0219ea6e3
ARG AGY_URL=https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.26-5842117080252416/linux-x64/cli_linux_x64.tar.gz
ARG AGY_SHA512=329e6075826b130477140cc53d19c51dc92336d417283902d33414a0bef4e3fbc9c504c93d8c3174ed5e2449d9378edffefbaeaca0c0a1c40a4b2fb74fb7fe81
ARG OPENCODE_VERSION=2.4.6
ARG OPENCODE_SHA256=fea03236fe825c9fcdebe879dc227d88031580656769fb38742ccdd7cce90fa9

FROM ${BASE_IMAGE} AS base-tools
ARG RUST_VERSION RUSTUP_VERSION RUSTUP_SHA256 GO_VERSION GO_SHA256 NODE_VERSION NODE_SHA256
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/go/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN apt-get update && apt-get install -y --no-install-recommends \
      bash build-essential ca-certificates curl gh git jq make \
      openssh-client pkg-config procps psmisc python3 ripgrep sqlite3 tar util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && git config --system credential.https://github.com.helper '' \
    && git config --system --add credential.https://github.com.helper \
      '!f() { if [ -r /run/secrets/team-agents-gh-token ]; then GH_TOKEN="$(tr -d "\r\n" < /run/secrets/team-agents-gh-token)" exec /usr/bin/gh auth git-credential "$@"; else exec /usr/bin/gh auth git-credential "$@"; fi; }; f'
RUN curl -fsSL -o /tmp/go.tgz "https://go.dev/dl/go${GO_VERSION}.linux-amd64.tar.gz" \
    && echo "${GO_SHA256}  /tmp/go.tgz" | sha256sum -c - \
    && tar -C /usr/local -xzf /tmp/go.tgz && rm -f /tmp/go.tgz
RUN curl -fsSL -o /tmp/node.tar.xz \
      "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" \
    && echo "${NODE_SHA256}  /tmp/node.tar.xz" | sha256sum -c - \
    && tar -C /usr/local --strip-components=1 -xJf /tmp/node.tar.xz && rm -f /tmp/node.tar.xz
RUN curl -fsSL -o /tmp/rustup-init \
      "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/x86_64-unknown-linux-gnu/rustup-init" \
    && echo "${RUSTUP_SHA256}  /tmp/rustup-init" | sha256sum -c - \
    && chmod 0755 /tmp/rustup-init \
    && /tmp/rustup-init -y --no-modify-path \
         --profile minimal --default-toolchain "${RUST_VERSION}" \
         --component rustfmt,clippy \
    && rm -f /tmp/rustup-init \
    && chmod -R a+rX "${RUSTUP_HOME}" "${CARGO_HOME}"
# The test runner of the gate (cargo-nextest) and the linters of `make lint`, with the pins and checksums of
# tools/install-linters.sh. They go where the runs' PATH finds them: a run cannot install them itself (every directory
# on its PATH is root's), and `make tools` would put cargo-nextest under the cargo volume, which is not on that PATH.
COPY tools/install-linters.sh /tmp/install-linters.sh
RUN CARGO_HOME=/usr/local/cargo bash /tmp/install-linters.sh /usr/local/bin \
    && rm -f /tmp/install-linters.sh

FROM base-tools AS harness-build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p agent -p agent-web \
    && cd agentbus && go build -o /out/agentbus . \
    && install -D -m 0755 /src/target/release/agent /out/agent \
    && install -D -m 0755 /src/target/release/agent-web /out/agent-web

FROM base-tools AS cli-claude
ARG CLAUDE_VERSION CLAUDE_SHA256
RUN mkdir -p /out && curl -fsSL -o /out/claude \
      "https://downloads.claude.ai/claude-code-releases/${CLAUDE_VERSION}/linux-x64/claude" \
    && echo "${CLAUDE_SHA256}  /out/claude" | sha256sum -c - && chmod 0755 /out/claude

FROM base-tools AS cli-codex
ARG CODEX_VERSION CODEX_SHA256 CODEX_CODE_MODE_HOST_SHA256 CODEX_EXEC_SERVER_SHA256
# Each pair is "<binary> <sha256>": the release tarball codex-<binary>-x86_64-unknown-linux-musl.tar.gz (codex itself
# for "codex") holds one file, installed as /out/<binary> next to codex, where the CLI looks for its helpers.
RUN mkdir -p /out && set -eu; \
    for pair in "codex ${CODEX_SHA256}" "codex-code-mode-host ${CODEX_CODE_MODE_HOST_SHA256}" \
                "codex-exec-server ${CODEX_EXEC_SERVER_SHA256}"; do \
      bin="${pair%% *}"; sum="${pair#* }"; \
      curl -fsSL -o "/tmp/${bin}.tgz" \
        "https://github.com/openai/codex/releases/download/rust-v${CODEX_VERSION}/${bin}-x86_64-unknown-linux-musl.tar.gz"; \
      echo "${sum}  /tmp/${bin}.tgz" | sha256sum -c -; \
      mkdir -p "/tmp/${bin}" && tar -C "/tmp/${bin}" -xzf "/tmp/${bin}.tgz"; \
      install -m 0755 "$(find "/tmp/${bin}" -type f -name "${bin}*" | head -n 1)" "/out/${bin}"; \
      rm -rf "/tmp/${bin}" "/tmp/${bin}.tgz"; \
    done

FROM base-tools AS cli-agy
ARG AGY_URL AGY_SHA512
RUN mkdir -p /out && curl -fsSL -o /tmp/agy.tgz "${AGY_URL}" \
    && echo "${AGY_SHA512}  /tmp/agy.tgz" | sha512sum -c - \
    && mkdir -p /tmp/agy && tar -C /tmp/agy -xzf /tmp/agy.tgz \
    && install -m 0755 "$(find /tmp/agy -type f -perm /111 | head -n 1)" /out/agy \
    && rm -rf /tmp/agy /tmp/agy.tgz

FROM base-tools AS cli-opencode
ARG OPENCODE_VERSION OPENCODE_SHA256
RUN mkdir -p /out && curl -fsSL -o /tmp/opencode.tgz \
      "https://github.com/anomalyco/opencode/releases/download/v${OPENCODE_VERSION}/opencode-linux-x64.tar.gz" \
    && echo "${OPENCODE_SHA256}  /tmp/opencode.tgz" | sha256sum -c - \
    && mkdir -p /tmp/opencode && tar -C /tmp/opencode -xzf /tmp/opencode.tgz \
    && install -m 0755 "$(find /tmp/opencode -type f -name 'opencode' | head -n 1)" /out/opencode \
    && rm -rf /tmp/opencode /tmp/opencode.tgz

FROM base-tools AS runtime
ENV AGENTS_PROMPTS_DIR=/usr/local/share/team-agents/prompts \
    DISABLE_AUTOUPDATER=1
COPY --from=harness-build /out/agent /out/agent-web /out/agentbus /usr/local/bin/
COPY --from=cli-claude /out/claude /usr/local/bin/claude
COPY --from=cli-codex /out/codex /out/codex-code-mode-host /out/codex-exec-server /usr/local/bin/
COPY --from=cli-agy /out/agy /usr/local/bin/agy
COPY --from=cli-opencode /out/opencode /usr/local/bin/opencode
COPY prompts/ /usr/local/share/team-agents/prompts/
ENTRYPOINT ["/usr/local/bin/agent"]
CMD ["daemon"]
