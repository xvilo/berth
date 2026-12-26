# A session image without the real Claude Code and GitHub, for run.sh.
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl git jq socat tini >/dev/null
RUN useradd --uid 1000 --home-dir /home/agent agent \
    && git init -q -b main /tmp/seed \
    && git -C /tmp/seed -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m one \
    && git clone -q --bare /tmp/seed /srv/origin.git \
    && chown -R 1000:1000 /srv/origin.git
COPY --from=docker:29.10.2-cli /usr/local/bin/docker /usr/local/bin/
COPY --from=docker:29.10.2-cli /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins
COPY session/berth-ports session/berth-session session/gh /usr/local/bin/
COPY test/e2e/gh /usr/bin/gh
COPY test/e2e/claude /usr/local/bin/claude
ENV BERTH_CLONE_URL=/srv/origin.git BERTH_RETRY_SECONDS=1
USER 1000:1000
ENTRYPOINT ["/usr/bin/tini", "--", "berth-session", "run"]
