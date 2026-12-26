# The Docker engine a session gets next to it, see berth-engine. The version is
# fixed because berth-engine depends on how Docker starts in rootless mode: run
# test/e2e/run.sh with a new one.
FROM docker:29.10.2-dind
RUN apk add --no-cache bash jq socat
COPY berth-engine berth-ports /usr/local/bin/
ENTRYPOINT ["berth-engine", "run"]
