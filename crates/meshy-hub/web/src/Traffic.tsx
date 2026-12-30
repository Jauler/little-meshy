import { type ReactNode, useEffect, useRef, useState } from "react";
import { type Data, message, request, urlKey } from "./api";
import { bytes, day, percent, span, time } from "./text";
import type { Bytes, History, Link, MemberInfo, Paths } from "./types";

const RANGES = [
  { hours: 24, name: "24 hours" },
  { hours: 7 * 24, name: "7 days" },
  { hours: 30 * 24, name: "30 days" },
];
/** Devices only report every few minutes */
const REFRESH_SECONDS = 60;

/** The earlier answer stays until the next one is there, marked as outdated */
export function useTraffic<T>(path: string, now: number) {
  const [state, setState] = useState<{ path: string; answer: T } | null>(null);
  const [failure, setFailure] = useState("");
  const round = Math.floor(now / REFRESH_SECONDS);
  const latest = useRef(0);
  useEffect(() => {
    const mine = ++latest.current;
    request<T>("GET", path).then(
      (answer) => {
        if (mine !== latest.current) return;
        setState({ path, answer });
        setFailure("");
      },
      (error) => mine === latest.current && setFailure(message(error)),
    );
  }, [path, round]);
  return { answer: state?.answer, stale: state?.path !== path, failure };
}

function useHistory(hours: number, now: number, member?: string) {
  const whose = member === undefined ? "" : `&member=${urlKey(member)}`;
  const { answer, ...rest } = useTraffic<History>(`traffic?hours=${hours}${whose}`, now);
  return { history: answer, ...rest };
}

type Split = { direct: number; relayed: number };
type Measure = (b: Bytes) => number;
const both: Measure = (b) => b.sent + b.received;
/** Among all devices, everything received was also sent by one of them */
const sent: Measure = (b) => b.sent;

const split = (p: Paths, measure: Measure): Split => ({
  direct: measure(p.direct),
  relayed: measure(p.relayed),
});
const total = (s: Split) => s.direct + s.relayed;

function Range({ hours, change }: { hours: number; change: (hours: number) => void }) {
  return (
    <div className="choice" role="group" aria-label="Time">
      {RANGES.map((r) => (
        <button
          key={r.hours}
          type="button"
          aria-pressed={r.hours === hours}
          onClick={() => change(r.hours)}
        >
          {r.name}
        </button>
      ))}
    </div>
  );
}

/** The next of 1, 2, 5, 10, 20... above the highest column */
function top(highest: number): number {
  const power = 10 ** Math.floor(Math.log10(Math.max(highest, 1)));
  return [1, 2, 5, 10].map((n) => n * power).find((n) => n >= highest) ?? highest;
}

function when(history: History, i: number): string {
  const from = history.from + i * history.step;
  const to = from + history.step;
  const end = day(from) === day(to) ? time(to) : `${day(to)}, ${time(to)}`;
  return `${day(from)}, ${time(from)} to ${end}`;
}

function Chart({ history, measure }: { history: History; measure: Measure }) {
  const steps = history.steps.map((s) => split(s, measure));
  const height = top(Math.max(...steps.map(total)));
  const label = history.step < 6 * 3600 ? time : day;
  const at = (part: number) => history.from + part * steps.length * history.step;
  const parts = [
    { name: "relayed", key: "relayed" },
    { name: "direct", key: "direct" },
  ] as const;
  return (
    <>
      <div className="chart">
        <div className="ticks" aria-hidden="true">
          <span>{bytes(height / 2)}</span>
          <span>{bytes(height)}</span>
          {[0, 0.5, 1].map((part) => (
            <i key={part} style={{ bottom: `${part * 100}%` }}>
              {bytes(part * height)}
            </i>
          ))}
        </div>
        <div className="columns">
          {[0.5, 1].map((part) => (
            <div key={part} className="grid" style={{ bottom: `${part * 100}%` }} />
          ))}
          {steps.map((step, i) => (
            <div
              key={history.from + i * history.step}
              className="column"
              role="img"
              tabIndex={0}
              aria-label={`${when(history, i)}: ${bytes(step.direct)} direct, ${bytes(step.relayed)} relayed`}
            >
              {parts
                .filter(({ key }) => step[key] > 0)
                .map(({ key }) => (
                  <div
                    key={key}
                    className={`part ${key}`}
                    style={{ height: `${(step[key] / height) * 100}%` }}
                  />
                ))}
              <div className="tip">
                {when(history, i)}
                {parts.map(({ key, name }) => (
                  <span key={key} className="path">
                    <span className={`swatch ${key}`} />
                    <strong>{bytes(step[key])}</strong> {name}
                  </span>
                ))}
              </div>
            </div>
          ))}
        </div>
        <div className="dates" aria-hidden="true">
          <span>{label(at(0))}</span>
          <span>{label(at(0.5))}</span>
          <span>now</span>
        </div>
      </div>
      <details>
        <summary>Show as a table</summary>
        <div className="tall">
          <table>
            <thead>
              <tr>
                <th scope="col">Time</th>
                <th scope="col" className="number-cell">
                  Direct
                </th>
                <th scope="col" className="number-cell">
                  Relayed
                </th>
              </tr>
            </thead>
            <tbody>
              {steps.map((step, i) => (
                <tr key={history.from + i * history.step}>
                  <td>{when(history, i)}</td>
                  <td className="number-cell">{bytes(step.direct)}</td>
                  <td className="number-cell">{bytes(step.relayed)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </>
  );
}

function Panel({ history, measure, note }: { history: History; measure: Measure; note: string }) {
  const all = history.steps
    .map((s) => split(s, measure))
    .reduce((a, b) => ({ direct: a.direct + b.direct, relayed: a.relayed + b.relayed }));
  return (
    <div className="panel traffic">
      <div className="total">
        <div>
          <strong>{bytes(total(all))}</strong>{" "}
          <small>
            {total(all) > 0 && `${percent(all.direct, total(all))} direct, `}
            {note}
          </small>
        </div>
        <div className="keys">
          <span>
            <span className="swatch direct" />
            Direct
          </span>
          <span>
            <span className="swatch relayed" />
            Relayed
          </span>
        </div>
      </div>
      <Chart history={history} measure={measure} />
    </div>
  );
}

function Share({ paths }: { paths: Paths }) {
  const parts = split(paths, both);
  if (total(parts) === 0) return <>–</>;
  return (
    <>
      {percent(parts.direct, total(parts))}
      <div className="parts" aria-hidden="true">
        {(["direct", "relayed"] as const)
          .filter((key) => parts[key] > 0)
          .map((key) => (
            <div key={key} className={`part ${key}`} style={{ flex: `${parts[key]} 1 0` }} />
          ))}
      </div>
    </>
  );
}

type Row = { member: MemberInfo; path?: ReactNode };

/** What each of them exchanged */
function Table({ rows, history, withPath }: { rows: Row[]; history: History; withPath: boolean }) {
  const none = { sent: 0, received: 0 };
  return (
    <div className="panel scroll">
      <table>
        <thead>
          <tr>
            <th scope="col">Device</th>
            {withPath && <th scope="col">Path</th>}
            <th scope="col" className="number-cell">
              Sent
            </th>
            <th scope="col" className="number-cell">
              Received
            </th>
            <th scope="col" className="wide">
              Direct share
            </th>
          </tr>
        </thead>
        <tbody>
          {rows.map(({ member, path }) => {
            const found = history.devices.find((d) => d.key === member.key);
            const paths = found ?? { direct: none, relayed: none };
            return (
              <tr key={member.key}>
                <td>
                  <a className="row" href={`#/devices/${member.name}`}>
                    {member.name}
                  </a>
                </td>
                {withPath && <td>{path}</td>}
                {(["sent", "received"] as const).map((way) => (
                  <td key={way} className="number-cell">
                    {bytes(paths.direct[way] + paths.relayed[way])}
                    {found && found.peak[way] > 0 && (
                      <small>up to {bytes(found.peak[way])}/s</small>
                    )}
                  </td>
                ))}
                <td className="wide share">
                  <Share paths={paths} />
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export const LINKS: Record<Link, { name: string; swatch: string }> = {
  direct: { name: "Direct", swatch: "direct" },
  relay: { name: "Relayed", swatch: "relayed" },
  idle: { name: "Idle", swatch: "" },
  offline: { name: "Not connected", swatch: "" },
};

function Path({ member, peer }: { member: MemberInfo; peer: MemberInfo }) {
  const link = member.links?.peers.find((p) => p.key === peer.key);
  if (!link) return <>Not reported</>;
  const { name, swatch } = LINKS[link.link];
  return (
    <>
      <span className="path">
        <span className={`swatch ${swatch}`} />
        {name}
      </span>
      {link.endpoint && <small className="mono">{link.endpoint}</small>}
      {link.link === "idle" && <small>nothing sent lately</small>}
    </>
  );
}

function Failure({ text }: { text: string }) {
  return (
    <div role="alert" className="note bad">
      <strong>The traffic can’t be shown.</strong> {text}
    </div>
  );
}

export function NetworkTraffic({ data }: { data: Data }) {
  const [hours, setHours] = useState(24);
  const { history, stale, failure } = useHistory(hours, data.hub.now);
  const rows = data.members
    .filter((m) => history?.devices.some((d) => d.key === m.key))
    .map((member) => ({ member }));
  return (
    <section aria-labelledby="traffic">
      <div className="bar">
        <h2 id="traffic">Traffic</h2>
        <Range hours={hours} change={setHours} />
      </div>
      {failure && <Failure text={failure} />}
      {history && rows.length === 0 && (
        <p className="empty">
          No device has reported traffic in this time. Devices do it when they ask the hub for
          changes.
        </p>
      )}
      {history && rows.length > 0 && (
        <div className={stale ? "stack stale" : "stack"}>
          <Panel history={history} measure={sent} note="sent between devices" />
          <Table rows={rows} history={history} withPath={false} />
        </div>
      )}
    </section>
  );
}

export function DeviceTraffic({ data, member }: { data: Data; member: MemberInfo }) {
  const [hours, setHours] = useState(24);
  const { history, stale, failure } = useHistory(hours, data.hub.now, member.key);
  const others = data.members.filter((m) => m !== member);
  const rows = others.map((peer) => ({
    member: peer,
    path: <Path member={member} peer={peer} />,
  }));
  const ago = member.links && Math.max(0, data.hub.now - member.links.reported_at);
  return (
    <section aria-labelledby="paths">
      <div className="bar">
        <div>
          <h2 id="paths">Paths and traffic</h2>
          <small>
            {ago === null
              ? "Paths not reported since the hub started"
              : `Paths as reported ${ago < 60 ? "just now" : `${span(ago)} ago`}`}
          </small>
        </div>
        <Range hours={hours} change={setHours} />
      </div>
      {failure && <Failure text={failure} />}
      {history && others.length === 0 && (
        <p className="empty">There is no other device yet that {member.name} could talk to.</p>
      )}
      {history && others.length > 0 && (
        <div className={stale ? "stack stale" : "stack"}>
          <Table rows={rows} history={history} withPath />
          <Panel history={history} measure={both} note="sent and received" />
        </div>
      )}
    </section>
  );
}
