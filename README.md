# little-meshy

little-meshy connects your own devices to each other in a private network, wherever they are. Each laptop, server and phone gets a fixed address, and the others can reach it there as if all of them were in the same building. This kind of network is called a mesh VPN (virtual private network).

- **You host it yourself.** A small program called the *hub* runs on a server of yours. It tells the devices about each other. You don't need an account with anyone.
- **Devices connect directly (peer-to-peer) when they can.** Their traffic then goes straight from one device to the other and does not pass through the hub. This often works through home routers too. When two devices can't find a direct path, the hub passes their traffic on. The traffic is encrypted with WireGuard in both cases.
- **It does more than connect devices.** You can reach other machines in the network of a device, such as a printer, send files between devices, and share the clipboard.
- **You manage everything in one place.** The hub has a web page where you invite devices and change their settings.

little-meshy runs on Linux and Android. It is built on [libtelio](https://github.com/NordSecurity/libtelio), a networking library by Nord Security. This is a young personal project, and nobody has audited its security.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="doc/images/overview-dark.png">
  <img alt="The hub's web page with a map of five devices. Lines between them show which are connected directly and which through the hub." src="doc/images/overview-light.png">
</picture>

## Security: you are responsible for your hub

**I do not want your data.** This project is therefore made for people who host it themselves. I don't run a hub for others, and the software doesn't contact any server of mine. The security of your network depends on the security of your hub, and keeping the hub secure is up to you.

A hub that nobody has tampered with can't read the traffic between your devices. The devices encrypt it for each other, and their private keys never leave them.

However, the hub decides which devices belong to the network, and the devices trust it. **Anyone who takes over your hub, or only its web page, controls your network.** They can add their own devices, send traffic for other networks through a device of theirs, and turn on services such as receiving files. Someone who controls the hub itself can go further. The devices learn each other's public keys from the hub, so this person could give them false keys and then read their traffic.

Please do the following:

- **Protect the web page with a password and with HTTPS.** The web page has no login of its own. In the instructions below, the web server nginx asks for the password. Choose a long one.
- **Protect the server.** Install its security updates, and limit who can log in to it.
- **Keep invites secret until they are used.** Anyone who has an invite can join your network with it. An invite works once, and it expires after 24 hours unless you choose another time.
- **Remove a device on the web page when you lose it.**
- **Back up the folder `/var/lib/meshy-hub`, and store the copy safely.** It contains the hub's private key. Without this key, all devices have to be invited again.

**There is no firewall between your devices.** Every device can reach every network service that listens on the others. Only invite devices that you trust.

## Features

### Invite a device

Enter a name on the web page. Then scan the QR code with a phone, or paste the code on a computer. The animation leaves out the seconds in which the new device joins.

![The web page creates an invite with a QR code. Afterwards the new device is on the map.](doc/images/invite.gif)

### Use it from the command line

This recording shows which devices are connected, sends a file to another device, and reaches a storage server (NAS) that is in the network of a third device.

![A terminal with the commands "meshy status", "meshy send" and "ping"](doc/images/terminal.gif)

### Use names instead of addresses

Every device has a name that ends with `.meshy`. If you called a device `laptop`, you can reach it as `laptop.meshy`, for example with `ssh laptop.meshy` or in a browser. Anything in front of the name leads to the same device, so `photos.laptop.meshy` works too. This helps when one device runs several websites.

You can change `.meshy` to another ending (the "top-level domain") in the settings of the hub, or turn the names off.

### Send files and share the clipboard

- **Files:** use `meshy send` on Linux, or the share button of any app on Android. Files are encrypted on the way, like all other traffic.
- **Clipboard:** send the text that you copied on one device, and paste it on another. This works on Android and on Linux with the desktop sway. It should also work with KDE, but nobody has tested that yet.

### Reach other machines in the network of a device

A Linux device can give the others access to the network that it is in, for example your network at home. You can then use a printer or NAS there without installing anything on it. You choose whether all devices get this access or only some.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="doc/images/routes-dark.png">
  <img alt="The page for routes. All devices reach the network 192.168.50.0/24 through the device home-server." src="doc/images/routes-light.png">
</picture>

### More

- **It saves battery on phones.** By default, a phone keeps a direct path to another device only while the two exchange enough traffic.
- **You can exclude Android apps.** Some apps don't work while a VPN is on. The app has a list of apps that don't use little-meshy. Android Auto is on this list from the start.
- **You can collect logs for troubleshooting.** When something goes wrong, devices can send their logs to one of your own devices. This is off until you turn it on.

## Set up your own network

You need:

- a server with a public IPv4 address, running Debian or Ubuntu
- a domain name that points to this address
- the files from the [latest release](https://github.com/Jauler/little-meshy/releases): the package `meshy-hub` for the server, the package `meshyd` for each Linux device, and the app for Android. The packages exist for amd64, arm64 and armhf.

### 1. Install the hub on the server

Allow these ports in the firewall of the server and of your hosting provider:

| Port | Used for |
|---|---|
| TCP 80 | Getting the certificate for HTTPS |
| TCP 443 | The devices and the web page |
| UDP 3479 and 3480 | Helping devices to find direct paths |

Copy the `meshy-hub` package to the server. Run these commands as root, in the folder with the package:

    apt install ./meshy-hub_*_$(dpkg --print-architecture).deb nginx apache2-utils python3-certbot-nginx
    nano /etc/meshy-hub/hub.toml

In this file, remove the `#` in front of `url` and `public_ip`. Set `url` to your domain name with `https://` in front, and `public_ip` to the address of the server. Then start the hub:

    systemctl enable --now meshy-hub

The hub can't be reached from outside yet. nginx will pass requests on to it, and will ask for a password before it shows the web page. Replace `YOUR.DOMAIN` with your domain name:

    htpasswd -Bc /etc/nginx/meshy.htpasswd admin      # asks for a new password
    chown root:www-data /etc/nginx/meshy.htpasswd
    chmod 640 /etc/nginx/meshy.htpasswd
    sed 's/mesh.example.com/YOUR.DOMAIN/' /usr/share/doc/meshy-hub/examples/nginx.conf > /etc/nginx/sites-enabled/meshy
    systemctl reload nginx
    certbot --nginx -d YOUR.DOMAIN                    # turns on HTTPS

Open `https://YOUR.DOMAIN/admin/` and log in as `admin`. The page shows a network without devices.

You can also run the hub in a container. [doc/hub.md](doc/hub.md#on-a-server) describes how.

### 2. Add Linux devices

Create an invite on the web page. You can also run `meshy-hub invite laptop` on the server, where `laptop` is the name of the new device. Then run these commands as root on the device, in the folder with the `meshyd` package:

    apt install ./meshyd_*_$(dpkg --print-architecture).deb
    systemctl enable --now meshyd
    meshy join       # asks for the code of the invite
    meshy status     # shows the other devices and how they are connected

To let a user run `meshy` without root, add them to the group `meshy` with `usermod -aG meshy <user>`. The user has to log in again afterwards.

The package `meshyd` also installs `systemd-resolved`, if it isn't there yet. little-meshy needs it to find devices by their names. From then on, `systemd-resolved` handles all lookups of names on this computer, and it passes only the names of your devices to little-meshy. It may replace the package `resolvconf`.

If `systemd-resolved` was installed just now, restart the computer. Until then, the computer may not be able to open any website. This also applies when you update from a version before 0.6.0. Check afterwards that websites open.

Don't run `meshyd` on a device where the NordVPN app is running. Both use the addresses 100.64.0.0/10.

### 3. Add Android devices

You need Android 9 or newer. Install the file `little-meshy_*.apk` from the release. Then scan the QR code of an invite with the camera, or paste the code of the invite in the app.

If little-meshy was on before the phone restarted, it turns itself on again when you unlock the phone for the first time.

While little-meshy is on, your phone asks the DNS servers that are set in the hub for the addresses of websites. By default these are 1.1.1.1 and 1.0.0.1, which belong to the company Cloudflare. Names that only your home network knows, such as the name of your router, then don't work on the phone. To avoid both, change the DNS servers in the settings of the hub, or turn the names off.

If you have chosen a provider under "Private DNS" in the settings of Android, your phone asks only that provider, and it can't find your devices by name. Choose "Automatic" there to use the names.

If another app stops working while little-meshy is on, add it to "Apps without the mesh" in the little-meshy app.

### 4. Turn on what you need

File transfer, the shared clipboard and access to other networks are off at first. Turn them on for each device on the web page. Devices ask the hub for changes every 5 minutes. On Linux, `meshy refresh` asks at once.

- **Receive files** is on the page "Services". Turn it on for each device that should receive files.
  - On Linux, send files with `meshy send photo.jpg notes.txt laptop`. You can also use the menu of the file manager PCManFM, if the packages `zenity` and `libnotify-bin` are installed.
  - On Android, press the share button in any app and choose little-meshy. An Android device needs Android 10 or newer to receive files.
- **Shared clipboard** is on the page "Services" too. Turn it on for each device that should send or receive copied text.
  - On Linux, `meshy clipboard` has to run in your desktop session. In sway, add the line `exec meshy clipboard` to its settings. You can then paste what you sent from another device.
  - To send what you copied on Linux, run `meshy copy`. If you want this to happen every time you copy, turn on "Send automatically" in the options of the service.
  - On Android, select a text and choose "Send to my devices".
  - Without a desktop, `meshy copy` reads the text from its input, and `meshy paste` prints it.
- **Access to another network** is on the page "Routes".

## Developing

Builds and tests run in containers. See `./dev help` and [doc/testing.md](doc/testing.md).

## Getting the source

    git clone --recurse-submodules https://github.com/Jauler/little-meshy.git

or, in an existing checkout:

    git submodule update --init

## Layout

- `crates/`: our Rust code, see [doc/architecture.md](doc/architecture.md)
- `android/`: the Android app
- `tests/e2e/`: several nodes in containers
- `doc/`: decisions and inner workings, written for the AI agents that work on this project
- `libtelio/`: submodule, [our fork](https://github.com/Jauler/libtelio) with patches on the `meshy` branch, based on v8.1.3

## License

GPL-3.0-only, see [LICENSE](LICENSE). This is the license of libtelio, which our code
links to.
