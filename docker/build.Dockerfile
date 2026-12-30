# Build environment. "linux" builds and tests the Rust code, "android" adds what the
# app needs, "arm" what packages for ARM need, "web" builds the hub's web page. Use it
# through ./dev, which picks the stage.

FROM node:24-bookworm-slim AS web
ENV HOME=/cache/home npm_config_update_notifier=false

# bookworm, so the binaries also run on hosts with an older glibc
FROM rust:1.98.1-bookworm AS linux
RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends protobuf-compiler iproute2 iputils-ping nftables iptables \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add rustfmt clippy llvm-tools \
    && curl -fsSL https://github.com/taiki-e/cargo-llvm-cov/releases/download/v0.9.4/cargo-llvm-cov-x86_64-unknown-linux-gnu.tar.gz \
        | tar xz -C /usr/local/cargo/bin
# ./dev runs the container as the calling user
RUN mkdir -p /cache/target /cache/home && chmod -R 777 /cache /usr/local/cargo
ENV HOME=/cache/home CARGO_HOME=/cache/home/.cargo CARGO_TARGET_DIR=/cache/target BYPASS_LLT_SECRETS=1

# The libraries of the other architectures tell dpkg-shlibdeps what a package depends on
FROM linux AS arm
RUN dpkg --add-architecture arm64 && dpkg --add-architecture armhf && apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends gcc-aarch64-linux-gnu gcc-arm-linux-gnueabihf \
        libc6-dev-arm64-cross libc6-dev-armhf-cross \
        libc6:arm64 libc6:armhf libgcc-s1:arm64 libgcc-s1:armhf \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add aarch64-unknown-linux-gnu armv7-unknown-linux-gnueabihf
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc

FROM linux AS android
RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends openjdk-17-jdk-headless unzip \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android \
    && CARGO_HOME=/usr/local/cargo CARGO_TARGET_DIR=/tmp/t cargo install --locked --version 4.1.2 cargo-ndk \
    && rm -rf /tmp/t /usr/local/cargo/registry
ENV ANDROID_HOME=/opt/android ANDROID_NDK_HOME=/opt/android/ndk/26.3.11579264
RUN mkdir -p $ANDROID_HOME/cmdline-tools && cd /tmp \
    && curl -fsSLo t.zip https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip \
    && unzip -q t.zip && mv cmdline-tools $ANDROID_HOME/cmdline-tools/latest && rm t.zip \
    && yes | $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager --licenses >/dev/null \
    && $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager "platforms;android-35" "build-tools;35.0.1" "platform-tools" "ndk;26.3.11579264" >/dev/null \
    && chmod -R a+rwX $ANDROID_HOME
