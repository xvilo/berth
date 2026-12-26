# A session image without the real Claude Code and GitHub, for run.sh.
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends git jq tini >/dev/null
RUN useradd --uid 1000 --home-dir /home/agent agent \
    && git init -q -b main /tmp/seed \
    && git -C /tmp/seed -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m one \
    && git clone -q --bare /tmp/seed /srv/origin.git \
    && chown -R 1000:1000 /srv/origin.git
COPY session/berth-session /usr/local/bin/berth-session
COPY test/e2e/claude /usr/local/bin/claude
RUN ln -s /bin/true /usr/local/bin/gh
ENV BERTH_CLONE_URL=/srv/origin.git BERTH_RETRY_SECONDS=1
USER 1000:1000
ENTRYPOINT ["/usr/bin/tini", "--", "berth-session", "run"]
