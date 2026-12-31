# Past bugs

Root causes that took work to find, so that nobody has to find them twice. Search here
first when something looks familiar: the same cause often shows up in another place.

| Bug | Seen as |
|---|---|
| [nodes-without-a-session.md](nodes-without-a-session.md) | Two nodes can't ping each other for up to 30 s after a start, while their status says they're connected |
| [late-direct-connection.md](late-direct-connection.md) | Direct connections took 25 s longer than needed |
| [linux-pairs-stay-relayed.md](linux-pairs-stay-relayed.md) | Two Linux machines stay on the relay, however much they talk |
| [quiet-paths-switching.md](quiet-paths-switching.md) | A quiet pair switches between direct and the relay for minutes, often with a sleeping phone |
| [idle-pairs-shown-as-relayed.md](idle-pairs-shown-as-relayed.md) | An E2E test waits in vain for quiet pairs to become idle, they stay "relay" |
| [old-ping-answers.md](old-ping-answers.md) | No connection for over a minute right after a switch to a direct path |
| [unreachable-addresses.md](unreachable-addresses.md) | A direct path works in only one direction for some seconds. The node has addresses in several networks |
| [hub-without-web-page.md](hub-without-web-page.md) | The hub was deployed without its web page, though the build succeeded |
| [nested-log-lines.md](nested-log-lines.md) | E2E tests fail one after another, "meshyd isn't running" |
| [moved-networks.md](moved-networks.md) | A device lost all connections when a network got another gateway, "Failed to execute" |
| [closed-stdout.md](closed-stdout.md) | libtelio panicked when nobody read its output |

## Adding one

When the cause was not obvious from the symptom. One file per bug, with: what was seen, the
root cause, how it was proven, the fix, and what to learn from it. Also name explanations
that turned out wrong. Say what is proven and what isn't, as in the other docs.

Bugs that aren't fixed yet are in `bugs.txt`.
