import type { Data } from "./api";
import { Network } from "./Network";
import { kindOf, usageText } from "./Services";
import { seen, settingsState } from "./text";
import { NetworkTraffic } from "./Traffic";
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
  const services = members.flatMap((m) =>
    m.services.flatMap((s) => {
      const [bad, text] = usageText(m, s);
      const title = kindOf(members, s.name).title;
      return bad ? [{ text: `${title} on ${m.name}: ${text}.`, to: "#/services" }] : [];
    }),
  );
  return [
    ...offline.map((m) => ({ text: `${m.name} is offline, ${seen(m, hub.now)}.`, to: page(m) })),
    ...refused.map((m) => ({
      text: `${m.name} couldn’t use its new settings.`,
      to: `${page(m)}/settings`,
    })),
    ...services,
    ...waitingNotes,
  ];
}

export function Overview({ data }: { data: Data }) {
  const { hub, members } = data;
  const online = members.filter((m) => m.on_relay).length;
  const attention = notes(data);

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
      <Network data={data} />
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
                  Version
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
                  <td className="wide">{m.version ?? "Not known yet"}</td>
                  <td className="wide">{settingsState(m)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <NetworkTraffic data={data} />
    </>
  );
}
