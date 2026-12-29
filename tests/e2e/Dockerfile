FROM golang:1.25-bookworm AS build
RUN go install tailscale.com/cmd/derper@v1.90.9

FROM debian:bookworm-slim AS relay
COPY --from=build /go/bin/derper /usr/local/bin/
# Plain HTTP. The mesh doesn't need more, because it encrypts end to end.
CMD ["derper", "-a", ":8765", "-http-port", "-1", "-c", "/tmp/derper.json", "-stun=false"]

# meshyd comes from the build cache volume, so it isn't copied for every change
FROM debian:bookworm-slim AS node
RUN apt-get update && apt-get install -y --no-install-recommends \
        iproute2 iptables iputils-ping procps && rm -rf /var/lib/apt/lists/*
ENV PATH=/cache/target/debug:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
CMD ["sleep", "infinity"]

# The emulator itself comes from the SDK on this machine
FROM debian:bookworm-slim AS android
RUN apt-get update && apt-get install -y --no-install-recommends \
        openjdk-17-jre-headless iproute2 procps libgl1 libpulse0 libnss3 libxcomposite1 \
        libxcursor1 libxi6 libxtst6 libasound2 libx11-xcb1 libxkbcommon-x11-0 libxkbfile1 \
        libdbus-1-3 libxcb-xinerama0 libxcb-cursor0 libsm6 && rm -rf /var/lib/apt/lists/*
ENV ANDROID_HOME=/sdk ANDROID_SDK_ROOT=/sdk ANDROID_AVD_HOME=/avd HOME=/root \
    PATH=/sdk/platform-tools:/sdk/emulator:/usr/sbin:/usr/bin:/sbin:/bin
COPY emulator.sh /
CMD ["/emulator.sh"]
