# meshyd and the hub come from the build cache volume, so they aren't copied for every change.
# tuspy is a client for the protocol of the service "files" that isn't ours. sway is a desktop
# for the shared clipboard, which works without a screen. systemd-resolved needs D-Bus, but not
# systemd.
FROM debian:bookworm-slim AS node
RUN apt-get update && apt-get install -y --no-install-recommends \
        curl dbus iproute2 iptables iputils-ping nftables procps python3-tuspy socat \
        sway systemd-resolved wl-clipboard && rm -rf /var/lib/apt/lists/*
COPY dns.py /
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
ENTRYPOINT ["/emulator.sh"]
