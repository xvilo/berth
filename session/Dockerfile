# syntax=docker/dockerfile:1.7
# What a session runs in. For a repository that needs more, build an image
# FROM this one and name it in berth's rules.
FROM mcr.microsoft.com/devcontainers/base:2.2.7-bookworm

ADD --chmod=0644 https://cli.github.com/packages/githubcli-archive-keyring.gpg /etc/apt/keyrings/githubcli.gpg
ADD --chmod=0644 https://mise.jdx.dev/gpg-key.pub /etc/apt/keyrings/mise.asc
ADD --chmod=0644 https://download.docker.com/linux/debian/gpg /etc/apt/keyrings/docker.asc
RUN arch=$(dpkg --print-architecture) \
    && echo "deb [arch=$arch signed-by=/etc/apt/keyrings/githubcli.gpg] https://cli.github.com/packages stable main" \
        > /etc/apt/sources.list.d/github-cli.list \
    && echo "deb [arch=$arch signed-by=/etc/apt/keyrings/mise.asc] https://mise.jdx.dev/deb stable main" \
        > /etc/apt/sources.list.d/mise.list \
    && echo "deb [arch=$arch signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian bookworm stable" \
        > /etc/apt/sources.list.d/docker.list \
    && apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends build-essential gh jq mise ripgrep socat tini \
        docker-buildx-plugin docker-ce-cli docker-compose-plugin \
    && rm -rf /var/lib/apt/lists/*

RUN usermod --login agent --home /home/agent --move-home vscode \
    && groupmod --new-name agent vscode \
    && sed 's/vscode/agent/g' /etc/sudoers.d/vscode > /etc/sudoers.d/agent \
    && chmod 0440 /etc/sudoers.d/agent \
    && rm /etc/sudoers.d/vscode

COPY berth-ports berth-session gh /usr/local/bin/

# Claude Code and mise's tools live in the home volume, so they stay across
# restarts and can update themselves. The volume can move to a node with another
# architecture, so mise keeps the tools for each apart.
ARG TARGETARCH
ENV HOME=/home/agent \
    MISE_DATA_DIR=/home/agent/.local/share/mise-$TARGETARCH \
    PATH=/home/agent/.local/bin:/home/agent/.local/share/mise-$TARGETARCH/shims:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR /home/agent
USER 1000:1000
ENTRYPOINT ["/usr/bin/tini", "--", "berth-session", "run"]
