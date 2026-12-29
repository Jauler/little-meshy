# Docs for agents

Decisions, their reasons, and inner workings that are not obvious from the code.
Read the relevant doc before changing the area it covers, and update it in the
same change if it stops being true.

| Doc | Read it when working on |
|---|---|
| [lan-routing.md](lan-routing.md) | Access to LANs behind nodes, routes, exit nodes, the libtelio fork |

## Writing docs

- One topic per file, listed in the table above.
- Record what was decided, why, and what was rejected. Don't restate the code.
- Refer to code by file and function name; line numbers go stale.
- Say how a claim is known: tested, read from code, or assumed.
