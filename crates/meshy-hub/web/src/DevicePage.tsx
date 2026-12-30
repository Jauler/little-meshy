import { useState } from "react";
import { type Data, memberPath, message, request } from "./api";
import { Dot } from "./App";
import { DirectPaths } from "./DirectPaths";
import { DeviceServices } from "./Services";
import { SettingsForm } from "./SettingsForm";
import { date, seen } from "./text";
import { DeviceTraffic } from "./Traffic";
import type { MemberInfo } from "./types";

type Props = {
  member: MemberInfo;
  data: Data;
  tab: "monitoring" | "services" | "settings";
  refresh: () => Promise<void>;
};

function Remove({ member, refresh }: Pick<Props, "member" | "refresh">) {
  const [asking, setAsking] = useState(false);
  const [error, setError] = useState("");
  const remove = async () => {
    try {
      await request("DELETE", memberPath(member.key));
      location.hash = "#/";
      await refresh();
    } catch (e) {
      setError(message(e));
    }
  };
  return (
    <section className="panel remove">
      {asking ? (
        <>
          <div>
            <strong>Remove {member.name}?</strong> The relay cuts it off at once, and the other
            devices when they ask the hub next. To come back it needs a new invite.
            {error && <div role="alert" className="wrong">{error}</div>}
          </div>
          <div className="actions">
            <button type="button" className="danger" onClick={remove}>
              Remove it
            </button>
            <button type="button" className="secondary" onClick={() => setAsking(false)}>
              Keep it
            </button>
          </div>
        </>
      ) : (
        <>
          <div>Lost it, or don’t need it any more?</div>
          <button type="button" className="secondary wrong" onClick={() => setAsking(true)}>
            Remove from the network
          </button>
        </>
      )}
    </section>
  );
}

export function DevicePage({ member, data, tab, refresh }: Props) {
  const { applied, name, on_relay } = member;
  const at = `#/devices/${name}`;
  const current = (on: boolean) => (on ? ("page" as const) : undefined);
  return (
    <>
      <header className="who">
        <div>
          <h1>{name}</h1>
          <span className="state">
            <Dot on={on_relay} />
            {on_relay ? "Online" : "Offline"}, {seen(member, data.hub.now)}
          </span>
        </div>
        <dl>
          <div>
            <dt>Address</dt>
            <dd className="mono">{member.ip}</dd>
          </div>
          <div>
            <dt>Version</dt>
            <dd>{member.version ?? "Not known yet"}</dd>
          </div>
          <div>
            <dt>Joined</dt>
            <dd>{date(member.joined_at)}</dd>
          </div>
          <div>
            <dt>Public key</dt>
            <dd className="mono key">{member.key}</dd>
          </div>
        </dl>
      </header>
      <nav className="tabs" aria-label={name}>
        <a href={at} aria-current={current(tab === "monitoring")}>
          Monitoring
        </a>
        <a href={`${at}/services`} aria-current={current(tab === "services")}>
          Services
        </a>
        <a href={`${at}/settings`} aria-current={current(tab === "settings")}>
          Settings
        </a>
      </nav>
      {applied.state === "refused" && (
        <div role="status" className="note bad">
          <strong>{name} couldn’t use its new settings,</strong> so it keeps running with the ones
          before. It reported: <span className="mono">{applied.problem}</span>
        </div>
      )}
      {applied.state === "waiting" && (
        <div role="status" className="note">
          <strong>New settings are waiting for {name}.</strong>{" "}
          {on_relay
            ? "It picks them up when it asks the hub next."
            : "It gets them when it comes back online."}
        </div>
      )}
      {tab === "monitoring" && <DeviceTraffic data={data} member={member} />}
      {tab === "services" && <DeviceServices data={data} member={member} refresh={refresh} />}
      {tab === "settings" && (
        <>
          <DirectPaths member={member} data={data} refresh={refresh} />
          <SettingsForm
            all={data.settings}
            member={member}
            members={data.members}
            refresh={refresh}
          />
          <Remove member={member} refresh={refresh} />
        </>
      )}
    </>
  );
}
