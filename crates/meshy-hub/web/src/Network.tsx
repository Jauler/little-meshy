import { useState } from "react";
import type { Data } from "./api";
import { Dot } from "./App";
import { directOf } from "./DirectPaths";
import { bytes, percent, seen, span } from "./text";
import { LINKS, useTraffic } from "./Traffic";
import type { Bytes, Link, MemberInfo, PairTraffic } from "./types";

const HOURS = 24;

/** What is known about two devices, whoever said it */
type Pair = {
  a: MemberInfo;
  b: MemberInfo;
  /** `null` if neither of them has said since the hub started */
  link: Link | null;
  /** In both directions */
  data: number;
  /** In the faster direction, per second */
  peak: number;
};

const both = (b: Bytes) => b.sent + b.received;
const faster = (b: Bytes) => Math.max(b.sent, b.received);
const reported = (from: MemberInfo, to: MemberInfo) =>
  from.links?.peers.find((p) => p.key === to.key);

function pairOf(a: MemberInfo, b: MemberInfo, traffic: PairTraffic[]): Pair {
  // Both report the same traffic. Whoever says less has lost some of it.
  const views = traffic.filter(
    (t) => (t.member === a.key && t.key === b.key) || (t.member === b.key && t.key === a.key),
  );
  const at = (m: MemberInfo) => m.links?.reported_at ?? 0;
  const [newer, older] = at(a) >= at(b) ? [a, b] : [b, a];
  const other = (m: MemberInfo) => (m === a ? b : a);
  const link = reported(newer, other(newer)) ?? reported(older, other(older));
  return {
    a,
    b,
    link: a.on_relay && b.on_relay ? (link?.link ?? null) : "offline",
    data: Math.max(0, ...views.map((v) => both(v.direct) + both(v.relayed))),
    peak: Math.max(0, ...views.map((v) => faster(v.peak))),
  };
}

const swatch = (link: Link | null) => (link ? LINKS[link].swatch : "");
const has = (pair: Pair, member?: MemberInfo) => pair.a === member || pair.b === member;

/** From 1.5 for up to 20 MB to 7 for 40 GB and more. Ten times as much is always one step. */
function thickness(data: number): number {
  const part = (Math.log10(Math.max(data, 1)) - 7.3) / 3.3;
  return 1.5 + 5.5 * Math.min(1, Math.max(0, part));
}

type Place = { x: number; y: number };

/** Around the middle, in percent */
function places(count: number): Place[] {
  if (count === 1) return [{ x: 50, y: 50 }];
  // Two look better next to each other
  const start = count === 2 ? Math.PI : -Math.PI / 2;
  return Array.from({ length: count }, (_, i) => {
    const angle = start + (i / count) * 2 * Math.PI;
    // Many only fit in two rings
    const size = count > 10 && i % 2 === 1 ? 0.6 : 1;
    return { x: 50 + 37 * size * Math.cos(angle), y: 50 + 42 * size * Math.sin(angle) };
  });
}

function Legend() {
  return (
    <div className="legend">
      {(["direct", "relayed", ""] as const).map((path) => (
        <span key={path}>
          <svg width="26" height="8" aria-hidden="true">
            <path className={`line ${path}`} d="M0 4H26" strokeWidth={path ? 3.5 : 1.5} />
          </svg>
          {{ direct: "Direct", relayed: "Relayed", "": "Idle or not connected" }[path]}
        </span>
      ))}
      <span>
        <Dot on /> Online
      </span>
      <span>
        <Dot on={false} /> Offline
      </span>
    </div>
  );
}

type MapProps = {
  members: MemberInfo[];
  pairs: Pair[];
  chosen?: MemberInfo;
  choose: (member?: MemberInfo) => void;
};

function Map({ members, pairs, chosen, choose }: MapProps) {
  const ring = places(members.length);
  const place = (m: MemberInfo) => ring[members.indexOf(m)]!;
  const isCrowded = members.length > 8;
  const lines = pairs.filter((p) => p.data > 0 || swatch(p.link) !== "");
  const near = (p: Pair) => {
    const [from, to] = p.a === chosen ? [place(p.a), place(p.b)] : [place(p.b), place(p.a)];
    const at = (a: number, b: number) => `${a + (b - a) * 0.52}%`;
    return { left: at(from.x, to.x), top: at(from.y, to.y) };
  };
  return (
    <div className="map">
      <Legend />
      <div className={isCrowded ? "plot crowded" : "plot"}>
        <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
          {lines.map((p) => (
            <path
              key={p.a.key + p.b.key}
              className={`line ${swatch(p.link)} ${chosen && !has(p, chosen) ? "other" : ""}`}
              d={`M${place(p.a).x} ${place(p.a).y}L${place(p.b).x} ${place(p.b).y}`}
              strokeWidth={thickness(p.data)}
            />
          ))}
        </svg>
        {!isCrowded &&
          lines
            .filter((p) => has(p, chosen) && p.data > 0)
            .map((p) => (
              <span key={p.a.key + p.b.key} className="amount" aria-hidden="true" style={near(p)}>
                {bytes(p.data)}
              </span>
            ))}
        {members.map((m) => (
          <button
            key={m.key}
            type="button"
            className={m.on_relay ? "node" : "node off"}
            aria-pressed={m === chosen}
            onClick={() => choose(m === chosen ? undefined : m)}
            style={{ left: `${place(m).x}%`, top: `${place(m).y}%` }}
          >
            <Dot on={m.on_relay} />
            <span className="texts">
              <span className="name">{m.name}</span>
              <span className="hidden">{m.on_relay ? "online" : "offline"}</span>
              <span className="mono ip">{m.ip}</span>
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}

function Peer({ from, to, pair }: { from: MemberInfo; to: MemberInfo; pair: Pair }) {
  const own = pair.link === "offline" ? undefined : reported(from, to);
  const direct = directOf(from, to);
  return (
    <li>
      <div>
        <strong className="path">
          <Dot on={to.on_relay} />
          {to.name}
          <span className="hidden">{to.on_relay ? "online" : "offline"}</span>
        </strong>
        <span className="path">
          <span className={`swatch ${swatch(pair.link)}`} />
          {pair.link ? LINKS[pair.link].name : "Not reported"}
        </span>
        {direct !== "busy" && <small>Set to {direct} go direct</small>}
      </div>
      <div className="number-cell">
        <strong>{pair.data > 0 ? bytes(pair.data) : "–"}</strong>
        {own?.speed && <span>{bytes(faster(own.speed))}/s lately</span>}
        {pair.peak > 0 && <small>up to {bytes(pair.peak)}/s</small>}
      </div>
      {pair.link === "direct" && own?.endpoint && <small className="mono">{own.endpoint}</small>}
    </li>
  );
}

/** What the numbers of a device mean, and how old they are */
function measured({ links, on_relay }: MemberInfo, now: number): string {
  const amounts = `Data and top speeds are from the last ${HOURS} hours.`;
  if (!on_relay || !links) return amounts;
  const ago = Math.max(0, now - links.reported_at);
  const when = `reported ${ago < 60 ? "just now" : `${span(ago)} ago`}`;
  return links.measured_secs === null
    ? `${amounts} Its current speed is known after its next report.`
    : `${amounts} “Lately” is the average over ${span(links.measured_secs)}, ${when}.`;
}

function Chosen({ data, member, pairs }: { data: Data; member: MemberInfo; pairs: Pair[] }) {
  const peers = pairs
    .filter((p) => has(p, member))
    .map((pair) => ({ pair, to: pair.a === member ? pair.b : pair.a }))
    .sort((x, y) => y.pair.data - x.pair.data);
  return (
    <>
      <div>
        <h2 className="path">
          <Dot on={member.on_relay} />
          {member.name}
        </h2>
        <small>
          {member.on_relay ? "Online" : "Offline"}, {seen(member, data.hub.now)}
        </small>
        <small className="mono">{member.ip}</small>
      </div>
      {peers.length > 0 && (
        <>
          <ul>
            {peers.map(({ pair, to }) => (
              <Peer key={to.key} from={member} to={to} pair={pair} />
            ))}
          </ul>
          <small>{measured(member, data.hub.now)}</small>
        </>
      )}
      <a href={`#/devices/${member.name}`}>Open {member.name}</a>
    </>
  );
}

function Whole({ data, traffic }: { data: Data; traffic: PairTraffic[] }) {
  const { hub, members, invites } = data;
  // Among all devices, everything received was also sent by one of them
  const direct = traffic.reduce((sum, t) => sum + t.direct.sent, 0);
  const all = traffic.reduce((sum, t) => sum + t.relayed.sent, direct);
  const speeds = members
    .filter((m) => m.on_relay)
    .flatMap((m) => m.links?.peers ?? [])
    .flatMap((p) => p.speed ?? []);
  const facts = [
    {
      label: "Traffic",
      value: bytes(all),
      more: `${all > 0 ? `${percent(direct, all)} direct, ` : ""}in the last ${HOURS} hours`,
    },
    {
      label: "Speed lately",
      value: speeds.length ? `${bytes(speeds.reduce((sum, s) => sum + s.sent, 0))}/s` : "–",
      more: speeds.length ? "all devices together" : "not known yet",
    },
    {
      label: "Hub",
      value: "Running",
      more: `for ${span(hub.now - hub.started_at)}, version ${hub.version}`,
    },
    {
      label: "Invites",
      value: `${invites.length} open`,
      more: invites.length ? `for ${invites.map((i) => i.name).join(", ")}` : "nobody is expected",
    },
  ];
  return (
    <>
      <dl>
        {facts.map((f) => (
          <div key={f.label}>
            <dt>{f.label}</dt>
            <dd className="value">{f.value}</dd>
            <dd>{f.more}</dd>
          </div>
        ))}
      </dl>
      <small>Thicker lines carried more. Choose a device to see its links.</small>
    </>
  );
}

/** All devices with the links between them, and details about the chosen one */
export function Network({ data }: { data: Data }) {
  const [key, setKey] = useState<string>();
  const { members, hub } = data;
  const { answer, failure } = useTraffic<PairTraffic[]>(`traffic/pairs?hours=${HOURS}`, hub.now);
  const traffic = answer ?? [];
  const pairs = members.flatMap((a, i) =>
    members.slice(i + 1).map((b) => pairOf(a, b, traffic)),
  );
  // Nothing is chosen anymore when it has left
  const chosen = members.find((m) => m.key === key);
  return (
    <section aria-label="Network map" className="panel network">
      <Map members={members} pairs={pairs} chosen={chosen} choose={(m) => setKey(m?.key)} />
      <div className="details" aria-live="polite">
        {chosen ? (
          <Chosen data={data} member={chosen} pairs={pairs} />
        ) : (
          <Whole data={data} traffic={traffic} />
        )}
        {failure && <small className="wrong">The traffic can’t be shown. {failure}</small>}
      </div>
    </section>
  );
}
