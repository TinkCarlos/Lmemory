# Lmemory team server: the read-only MCP server over HTTP, for one team vault mounted read-only.
#
#   docker build -t lmemory:local .
#   docker run -d --name lmemory-team -p 8787:8787 \
#     -v /srv/team-vault:/vault:ro -v /etc/lmemory/token:/run/secrets/lmemory_token:ro \
#     lmemory:local
#
# The vault is never written; the full-text index lives in the container's own cache. See docs/TEAM.md.
FROM rust:1-slim-trixie AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates g++ && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY sdk/lmemory/view_ui ./sdk/lmemory/view_ui
COPY skill/lmemory/scripts/zones_en.psv skill/lmemory/scripts/canonical_sources.psv ./skill/lmemory/scripts/
COPY skill/lmemory/SKILL.md ./skill/lmemory/
COPY plugin/skills/lmemory/SKILL.md ./plugin/skills/lmemory/
COPY scripts/lmemory-opencode.mjs ./scripts/
COPY extras/cursor/lmemory.mdc extras/cursor/lmemory-ask-product.mdc ./extras/cursor/
COPY template ./template
COPY template-zh ./template-zh
RUN cargo build --release --locked
# Collect the runtime linker and the actual native dependencies for this architecture.
RUN set -eu; mkdir -p /runtime/usr/local/bin /runtime/home/lmemory/.cache /runtime/home/lmemory/.local /runtime/tmp; \
    chmod 1777 /runtime/tmp; chown -R 10001:10001 /runtime/home/lmemory; \
    cp target/release/lmemory /runtime/usr/local/bin/; \
    ldd target/release/lmemory > /tmp/linked; \
    ! grep -q "not found" /tmp/linked; \
    for lib in $(awk '$1 ~ /^\// {print $1} $3 ~ /^\// {print $3}' /tmp/linked); do cp -L --parents "$lib" /runtime; done; \
    cp --parents /etc/ssl/certs/ca-certificates.crt /runtime; \
    cp -a --parents /usr/share/zoneinfo /runtime

FROM scratch
LABEL org.opencontainers.image.source="https://github.com/TinkCarlos/Lmemory" \
      org.opencontainers.image.description="Lmemory team server: read-only MCP over HTTP for one team vault" \
      org.opencontainers.image.licenses="MIT"

COPY --from=builder /runtime/ /
USER 10001:10001
ENV HOME=/home/lmemory \
    LMEMORY_EMBED=0 \
    LMEMORY_NO_QUERY_LOG=1 \
    LMEMORY_CACHE_DIR=/home/lmemory/.cache/lmemory \
    LMEMORY_STATE_DIR=/home/lmemory/.local/state/lmemory
EXPOSE 8787
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s \
  CMD ["/usr/local/bin/lmemory", "mcp", "--healthcheck"]
ENTRYPOINT ["/usr/local/bin/lmemory", "mcp", "--http", "0.0.0.0:8787", \
            "--vault", "/vault", "--token-file", "/run/secrets/lmemory_token"]
CMD ["--label", "team"]
