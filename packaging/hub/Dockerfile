# Only runs the hub. ./dev hub builds the program first.
FROM debian:bookworm-slim AS prepare
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends libcap2-bin
COPY meshy-hub /
# For the WireGuard interfaces that answer STUN, without running as root
RUN setcap cap_net_admin+ep /meshy-hub

FROM debian:bookworm-slim
# Programs that become root when started. Nothing here needs them.
RUN find / -xdev -type f -perm /6000 -exec chmod a-s {} + \
    && useradd --system --uid 10001 --no-create-home hub
COPY --from=prepare /meshy-hub /usr/local/bin/
USER hub
# Also where `meshy-hub invite` and the other commands find it
CMD ["meshy-hub", "run"]
