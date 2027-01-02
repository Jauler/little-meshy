#!/bin/sh
# Runs a phone without a screen. Its virtual device only lives as long as the container.
set -eu
# A folder in the SDK's system-images, such as android-30/google_apis
image=$1
mkdir -p /avd/phone.avd
cat > /avd/phone.ini <<I
avd.ini.encoding=UTF-8
path=/avd/phone.avd
target=${image%/*}
I
cat > /avd/phone.avd/config.ini <<I
AvdId=phone
PlayStore.enabled=false
abi.type=x86_64
hw.cpu.arch=x86_64
hw.cpu.ncore=2
hw.ramSize=2048
hw.lcd.width=480
hw.lcd.height=800
hw.lcd.density=160
image.sysdir.1=system-images/$image/x86_64/
tag.id=${image#*/}
disk.dataPartition.size=2G
I
# Read all the time, because Android only keeps the last part. The app's Kotlin and Rust code
# log as "meshy", the rest tells what the system did. Times are like in the other logs.
while true; do
    adb wait-for-device logcat -v threadtime -v year -v UTC || true
    sleep 1
done > /tmp/log 2>&1 &
# The names of the phone's own network come from the hub's container, see dns.py
exec emulator -avd phone -dns-server 10.77.0.2 -no-window -no-audio -no-boot-anim -no-snapshot -no-metrics \
    -gpu swiftshader_indirect -memory 2048 -cores 2
