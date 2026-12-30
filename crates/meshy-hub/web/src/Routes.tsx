import { type FormEvent, useState } from "react";
import { type Data, message, request } from "./api";
import { Choice } from "./SettingsForm";
import type { MemberInfo, RouteChoice, RouteInfo } from "./types";

type Props = { data: Data; refresh: () => Promise<void> };

/** A single address is a network too, but nobody would write it like that */
const shown = (network: string) => network.replace(/\/32$/, "");

const nameOf = (members: MemberInfo[], key: string) =>
  members.find((m) => m.key === key)?.name ?? "a device that is gone";

/** For which devices, in the order of the menu */
function audience({ devices }: RouteInfo, members: MemberInfo[]): string {
  if (devices === null) return "all devices";
  const names = members.filter((m) => devices.includes(m.key)).map((m) => m.name);
  return names.length > 0 ? names.join(", ") : "no device";
}

/** What keeps it from working as it says, if anything */
function remarks(route: RouteInfo, members: MemberInfo[]): { bad: boolean; text: string }[] {
  const found = [];
  const network = shown(route.network);
  const gateway = members.find((m) => m.key === route.gateway);
  if (route.problem) {
    found.push({ bad: true, text: `${gateway?.name} lets nobody through: ${route.problem}.` });
  }
  if (route.unknown) {
    const text = `${gateway?.name} has no route to ${network}, except the one to the internet.`;
    found.push({ bad: true, text });
  }
  if (gateway && !gateway.on_relay) {
    const text = `${gateway.name} is offline, so ${network} can’t be reached through it.`;
    found.push({ bad: true, text });
  } else if (gateway?.applied.state === "waiting") {
    found.push({ bad: false, text: `${gateway.name} gets it when it asks the hub next.` });
  }
  for (const [key, by] of Object.entries(route.hidden)) {
    const own = by.map(shown);
    const whole = by.length === 1 && Number(by[0]?.split("/")[1]) <= Number(route.network.split("/")[1]);
    const text = whole
      ? `${nameOf(members, key)} doesn’t use it, as it reaches ${own.join(", ")} by itself.`
      : `${nameOf(members, key)} reaches a part of it by itself: ${own.join(", ")}.`;
    found.push({ bad: false, text });
  }
  return found;
}

/** For a new route, or one that is there already */
function RouteForm(props: Props & { route?: RouteInfo; done: () => void; cancel?: () => void }) {
  const { data, route, refresh, done, cancel } = props;
  const { members } = data;
  const [network, setNetwork] = useState(route ? shown(route.network) : "");
  const gateways = members.filter((m) => m.can_route || m.key === route?.gateway);
  const [picked, setPicked] = useState(route?.gateway ?? "");
  const [forAll, setForAll] = useState(!route || route.devices === null);
  const [chosen, setChosen] = useState(route?.devices ?? []);
  const [failure, setFailure] = useState("");
  const id = `route-${route?.id ?? "new"}`;
  const gateway = picked || (gateways[0]?.key ?? "");
  const others = members.filter((m) => m.key !== gateway);
  const devices = others.filter((m) => chosen.includes(m.key)).map((m) => m.key);

  const save = async (event: FormEvent) => {
    event.preventDefault();
    const choice: RouteChoice = { network, gateway, devices: forAll ? null : devices };
    try {
      if (route) await request("PUT", `routes/${route.id}`, choice);
      else await request("POST", "routes", choice);
      await refresh();
      setFailure("");
      done();
    } catch (e) {
      setFailure(message(e));
    }
  };
  const toggle = (key: string, on: boolean) =>
    setChosen(on ? [...chosen, key] : chosen.filter((k) => k !== key));

  return (
    <form className="options" onSubmit={save}>
      <div>
        <div className="setting">
          <div>
            <label htmlFor={`${id}-network`}>Network</label>
            <span className="help">
              A private one such as 192.168.50.0/24, or a single address in it.
            </span>
          </div>
          <div className="control">
            <input
              id={`${id}-network`}
              type="text"
              required
              autoComplete="off"
              spellCheck={false}
              placeholder="192.168.50.0/24"
              value={network}
              onChange={(e) => setNetwork(e.target.value)}
            />
          </div>
        </div>
        <div className="setting">
          <div>
            <label htmlFor={`${id}-gateway`}>Gateway</label>
            <span className="help">
              The device that passes everything on. It has to reach the network itself, and needs
              Linux.
            </span>
          </div>
          <div className="control">
            <select id={`${id}-gateway`} value={gateway} onChange={(e) => setPicked(e.target.value)}>
              {gateways.map((m) => (
                <option key={m.key} value={m.key}>
                  {m.name}
                </option>
              ))}
            </select>
          </div>
        </div>
        <div className="setting">
          <div>
            <strong>For</strong>
            <span className="help">
              {forAll
                ? "Also for devices that join later."
                : "The gateway keeps all others out of this network."}
            </span>
          </div>
          <div className="control">
            <Choice
              label="For"
              value={forAll}
              options={[
                [true, "All devices"],
                [false, "Chosen devices"],
              ]}
              pick={setForAll}
            />
            {!forAll && (
              <div className="boxes">
                {others.map((m) => (
                  <label key={m.key}>
                    <input
                      type="checkbox"
                      checked={chosen.includes(m.key)}
                      onChange={(e) => toggle(m.key, e.target.checked)}
                    />
                    {m.name}
                  </label>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
      <div className="actions">
        <button type="submit" className="primary">
          {route ? "Save" : "Add"}
        </button>
        {cancel && (
          <button type="button" className="secondary" onClick={cancel}>
            Cancel
          </button>
        )}
        {failure && (
          <span role="alert" className="wrong">
            {failure}
          </span>
        )}
      </div>
    </form>
  );
}

function Row({ data, route, refresh }: Props & { route: RouteInfo }) {
  const [open, setOpen] = useState<"" | "edit" | "remove">("");
  const [failure, setFailure] = useState("");
  const { members } = data;
  const network = shown(route.network);
  const remove = async () => {
    try {
      await request("DELETE", `routes/${route.id}`);
      await refresh();
    } catch (e) {
      setFailure(message(e));
    }
  };
  return (
    <li>
      <div className="service">
        <div>
          <strong className="mono">{network}</strong>
          <span className="state">
            Through {nameOf(members, route.gateway)}, for {audience(route, members)}
          </span>
          {remarks(route, members).map(({ bad, text }) => (
            <span key={text} className={bad ? "help wrong" : "help"}>
              {text}
            </span>
          ))}
        </div>
        <div className="actions">
          <button
            type="button"
            className="text"
            aria-expanded={open === "edit"}
            aria-label={`Change ${network}`}
            onClick={() => setOpen(open === "edit" ? "" : "edit")}
          >
            Change
          </button>
          <button
            type="button"
            className="secondary"
            aria-label={`Remove ${network}`}
            onClick={() => setOpen("remove")}
          >
            Remove
          </button>
        </div>
      </div>
      {open === "remove" && (
        <div role="alert" className="note">
          <strong>Remove the route to {network}?</strong> Open connections to it end when the
          devices ask the hub next.
          <div className="actions">
            <button type="button" className="danger" onClick={remove}>
              Remove it
            </button>
            <button type="button" className="secondary" onClick={() => setOpen("")}>
              Keep it
            </button>
          </div>
          {failure && <div className="wrong">{failure}</div>}
        </div>
      )}
      {open === "edit" && (
        <RouteForm
          data={data}
          route={route}
          refresh={refresh}
          done={() => setOpen("")}
          cancel={() => setOpen("")}
        />
      )}
    </li>
  );
}

export function Routes({ data, refresh }: Props) {
  const { members, routes } = data;
  // Starts the form for a new one again
  const [added, setAdded] = useState(0);
  const canAdd = members.some((m) => m.can_route);
  return (
    <>
      <header>
        <h1>Routes</h1>
        <p className="intro">
          Networks behind a device that others can reach through it, such as the one at home. To
          printers and everything else there, it looks as if the gateway itself was asking. When
          several routes fit, the most specific one counts. Changes arrive when a device asks the
          hub next, and briefly interrupt connections on phones.
        </p>
      </header>
      {routes.length === 0 && <div className="empty">There are no routes yet.</div>}
      {routes.length > 0 && (
        <ul className="panel services">
          {routes.map((route) => (
            <Row key={route.id} data={data} route={route} refresh={refresh} />
          ))}
        </ul>
      )}
      <section className="panel group" aria-labelledby="new-route">
        <h2 id="new-route">New route</h2>
        {canAdd ? (
          <RouteForm key={added} data={data} refresh={refresh} done={() => setAdded(added + 1)} />
        ) : (
          <p>
            No device can be the gateway yet. That needs Linux, and a version of meshyd that can do
            it. Devices tell the hub when they ask it next.
          </p>
        )}
      </section>
    </>
  );
}
