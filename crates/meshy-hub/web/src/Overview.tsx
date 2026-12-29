import type { Data } from "./api";
import { Dot } from "./App";
import { seen, settingsState, span } from "./text";
import type { MemberInfo } from "./types";

type Note = { text: string; to: string };

function notes({ hub, members }: Data): Note[] {
  const page = (m: MemberInfo) => `#/devices/${m.name}`;
  const offline = members.filter((m) => !m.on_relay);
  const refused = members.filter((m) => m.applied.state === "refused");
  const waiting = members.filter((m) => m.on_relay && m.applied.state === "waiting");
  const waitingNotes =
    waiting.length > 2
      ? [{ text: `New settings are waiting for ${waiting.length} devices.`, to: "#/settings" }]
      : waiting.map((m) => ({
          text: `New settings are waiting for ${m.name}.`,
          to: `${page(m)}/settings`,
        }));
  return [
    ...offline.map((m) => ({ text: `${m.name} is offline, ${seen(m, hub.now)}.`, to: page(m) })),
    ...refused.map((m) => ({
      text: `${m.name} couldn’t use its new settings.`,
      to: `${page(m)}/settings`,
    })),
    ...waitingNotes,
  ];
}

/** The hub in the middle, devices around it */
function Map({ members }: { members: MemberInfo[] }) {
  const places = members.map((member, i) => {
    const angle = (i / members.length) * 2 * Math.PI - Math.PI / 2;
    return { member, x: 50 + 37 * Math.cos(angle), y: 50 + 41 * Math.sin(angle) };
  });
  return (
    <div className="map">
      <div className="legend">
        <svg width="26" height="6" aria-hidden="true">
          <path d="M0 3H26" stroke="var(--edge)" strokeWidth="1.5" />
        </svg>
        Connected to the hub
      </div>
      <div className="plot">
        <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
          {places
            .filter(({ member }) => member.on_relay)
            .map(({ member, x, y }) => (
              <path
                key={member.key}
                d={`M50 50L${x.toFixed(1)} ${y.toFixed(1)}`}
                stroke="var(--edge)"
                strokeWidth="1.5"
                vectorEffect="non-scaling-stroke"
              />
            ))}
        </svg>
        <div className="hub">hub</div>
        {places.map(({ member, x, y }) => (
          <a
            key={member.key}
            href={`#/devices/${member.name}`}
            style={{ left: `${x}%`, top: `${y}%` }}
          >
            <Dot on={member.on_relay} />
            {member.name}
          </a>
        ))}
      </div>
    </div>
  );
}

export function Overview({ data }: { data: Data }) {
  const { hub, members, invites } = data;
  const online = members.filter((m) => m.on_relay).length;
  const attention = notes(data);
  const facts = [
    { label: "Hub", value: "Running", more: `for ${span(hub.now - hub.started_at)}` },
    { label: "Relay", value: `${online} connected`, more: "these can reach each other" },
    {
      label: "Invites",
      value: `${invites.length} open`,
      more: invites.length ? `for ${invites.map((i) => i.name).join(", ")}` : "nobody is expected",
    },
    { label: "Version", value: hub.version, more: "of the hub" },
  ];

  if (members.length === 0) {
    return (
      <>
        <h1>No devices yet</h1>
        <p className="intro">
          Create an invite for each device. It joins by scanning a QR code or with a code to paste.
        </p>
        <div>
          <a className="primary" href="#/invites">
            Invite a device
          </a>
        </div>
      </>
    );
  }
  return (
    <>
      <header className="title">
        <h1>
          {online} of {members.length} devices online
        </h1>
        <a className="primary" href="#/invites">
          Invite a device
        </a>
      </header>
      {attention.length > 0 && (
        <ul className="attention">
          {attention.map((n) => (
            <li key={n.text}>
              <span>{n.text}</span>
              <a href={n.to}>Open</a>
            </li>
          ))}
        </ul>
      )}
      <section aria-label="Network map" className="panel network">
        <Map members={members} />
        <dl>
          {facts.map((f) => (
            <div key={f.label}>
              <dt>{f.label}</dt>
              <dd className="value">{f.value}</dd>
              <dd>{f.more}</dd>
            </div>
          ))}
        </dl>
      </section>
      <section aria-labelledby="devices">
        <h2 id="devices">Devices</h2>
        <div className="panel scroll">
          <table>
            <thead>
              <tr>
                <th scope="col">Device</th>
                <th scope="col">State</th>
                <th scope="col" className="wide">
                  Address
                </th>
                <th scope="col" className="wide">
                  Settings
                </th>
              </tr>
            </thead>
            <tbody>
              {members.map((m) => (
                <tr key={m.key}>
                  <td>
                    <a className="row" href={`#/devices/${m.name}`}>
                      {m.name}
                    </a>
                  </td>
                  <td>
                    {m.on_relay ? "Online" : "Offline"}
                    <small>{seen(m, hub.now)}</small>
                  </td>
                  <td className="wide mono">{m.ip}</td>
                  <td className="wide">{settingsState(m)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <section aria-labelledby="traffic">
        <h2 id="traffic">Traffic, last 24 hours</h2>
        <p className="empty">Devices don’t report traffic yet. It appears here once they do.</p>
      </section>
    </>
  );
}
