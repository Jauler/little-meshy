import { type FormEvent, type ReactNode, useEffect, useState } from "react";
import { memberPath, message, request } from "./api";
import { sentence } from "./text";
import type { Checked, Draft, LogLevel, MemberInfo, Provider, Settings } from "./types";

type Key = keyof Settings;
type Values = Partial<Settings>;
type Props = {
  all: Settings;
  /** Without it, these are the settings for all */
  member?: MemberInfo;
  members: MemberInfo[];
  refresh: () => Promise<void>;
};

const PROVIDERS: [Provider, string][] = [
  ["local", "Local network"],
  ["stun", "STUN"],
  ["upnp", "UPnP"],
];
const LOG_LEVELS: [LogLevel, string][] = [
  ["debug", "Debug"],
  ["info", "Info"],
  ["warn", "Warnings"],
];
const CHECK_AFTER_MS = 250;

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const minutes = (choices: number[], value: number): [number, string][] =>
  // The command line can set others
  [...new Set([...choices, value])].sort((a, b) => a - b).map((n) => [n, `${n} min`]);

/** Separated by commas or spaces. What they may be is up to the hub. */
function parseServers(text: string): string[] | string {
  const servers = text.split(/[\s,]+/).filter(Boolean);
  const number = "(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)";
  const address = new RegExp(`^${number}(\\.${number}){3}$`);
  return servers.every((s) => address.test(s))
    ? servers
    : "use IPv4 addresses, separated by commas";
}

/** The object someone typed, or why it isn't one */
function parseExtra(text: string): Settings["extra"] | string {
  if (!text.trim()) return {};
  try {
    const value: unknown = JSON.parse(text);
    if (value && typeof value === "object" && !Array.isArray(value)) {
      return value as Settings["extra"];
    }
    return "It has to be a JSON object, like {\"ipv6\": true}.";
  } catch {
    return "This isn’t valid JSON yet.";
  }
}

export function Choice<T extends string | number | boolean>(props: {
  label: string;
  value: T;
  options: [T, string][];
  pick: (value: T) => void;
}) {
  return (
    <div role="group" aria-label={props.label} className="choice">
      {props.options.map(([value, label]) => (
        <button
          key={label}
          type="button"
          aria-pressed={value === props.value}
          onClick={() => props.pick(value)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

export function SettingsForm({ all, member, members, refresh }: Props) {
  const stored: Values = member ? member.overrides : all;
  const [edited, setEdited] = useState<Values | null>(null);
  // What was typed, which can't always be a value
  const [typed, setTyped] = useState<Partial<Record<Key, string>>>({});
  const [checked, setChecked] = useState<Checked | null>(null);
  const [failure, setFailure] = useState("");
  const [saved, setSaved] = useState(false);
  const [open, setOpen] = useState(false);
  const [result, setResult] = useState(false);

  const own = edited ?? stored;
  const values: Settings = { ...all, ...own };
  const key = member?.key ?? null;
  const asked = JSON.stringify({ member: key, values: own } satisfies Draft);

  // The rules are the hub's, so that they exist only once
  useEffect(() => {
    let outdated = false;
    const check = async () => {
      try {
        const answer = await request<Checked>("POST", "settings/check", JSON.parse(asked));
        if (!outdated) {
          setChecked(answer);
          setFailure("");
        }
      } catch (e) {
        if (!outdated) setFailure(message(e));
      }
    };
    const timer = setTimeout(check, CHECK_AFTER_MS);
    return () => {
      outdated = true;
      clearTimeout(timer);
    };
  }, [asked]);

  const set = <K extends Key>(name: K, value: Settings[K]) => {
    const next: Values = { ...own, [name]: value };
    if (member && same(value, all[name])) delete next[name];
    setEdited(next);
    setSaved(false);
  };
  const forget = (name: Key) => {
    const { [name]: _, ...rest } = typed;
    setTyped(rest);
  };
  const reset = (name: Key) => {
    const { [name]: _, ...rest } = own;
    setEdited(rest);
    forget(name);
  };
  const undo = () => {
    setEdited(null);
    setTyped({});
  };

  const wrong: Partial<Record<Key, string>> = { ...checked?.problems };
  for (const [name, text] of Object.entries(typed) as [Key, string][]) {
    if (name === "extra") {
      const extra = parseExtra(text);
      if (typeof extra === "string") wrong.extra = extra;
    } else if (name === "dns_servers") {
      const servers = parseServers(text);
      if (typeof servers === "string") wrong.dns_servers = servers;
    } else if (!/^\d{1,9}$/.test(text)) {
      wrong[name] = "use a whole number";
    }
  }
  const bad = Object.keys(wrong).length > 0;
  const changed = !same(values, { ...all, ...stored }) || Object.keys(typed).length > 0;

  const save = async (event: FormEvent) => {
    event.preventDefault();
    if (bad || !changed) return;
    try {
      const path = member ? `${memberPath(member.key)}/settings` : "settings";
      await request("PUT", path, own);
      await refresh();
      undo();
      setSaved(true);
      setFailure("");
    } catch (e) {
      setFailure(message(e));
    }
  };

  const row = (name: Key, label: string, help: string, field: string, control: ReactNode) => (
    <div className="setting" key={name}>
      <div>
        <label htmlFor={`s-${name}`}>{label}</label>
        {help && <div className="help">{help}</div>}
        {field && <code>{field}</code>}
      </div>
      <div className="control">
        {control}
        {wrong[name] && (
          <div role="alert" id={`e-${name}`} className="wrong">
            {sentence(wrong[name])}
          </div>
        )}
        {member && name in own && (
          <div className="own">
            Only for this device.{" "}
            <button type="button" className="text" onClick={() => reset(name)}>
              Use the setting for all
            </button>
          </div>
        )}
      </div>
    </div>
  );
  type NumberKey = { [K in Key]: Settings[K] extends number ? K : never }[Key];
  const number = (
    name: NumberKey,
    label: string,
    help: string,
    field: string,
    unit: string,
    canBeOff = false,
  ) =>
    row(
      name,
      label,
      help,
      field,
      <div className="number">
        <input
          id={`s-${name}`}
          inputMode="numeric"
          autoComplete="off"
          placeholder={canBeOff ? "off" : ""}
          aria-invalid={name in wrong}
          aria-describedby={name in wrong ? `e-${name}` : undefined}
          value={typed[name] ?? (canBeOff && values[name] === 0 ? "" : String(values[name]))}
          onChange={(e) => {
            const text = e.target.value.trim();
            if (canBeOff && text === "") {
              forget(name);
              set(name, 0);
            } else if (/^\d{1,9}$/.test(text)) {
              forget(name);
              set(name, Number(text));
            } else {
              setTyped({ ...typed, [name]: text });
              setSaved(false);
            }
          }}
        />
        <span>{unit}</span>
      </div>,
    );

  const waiting = members.filter((m) => m.applied.state !== "applied").length;
  const differing = member ? Object.keys(own).length : 0;
  const summary = !member
    ? "Timers, thresholds and how direct paths are found"
    : differing === 0
      ? "Same as for all devices"
      : `${differing} ${differing === 1 ? "setting on this page differs" : "settings on this page differ"} from the settings for all devices`;
  const note = bad
    ? "Something above needs fixing first."
    : !changed || !checked
      ? ""
      : checked.new_tunnel
        ? `${member ? member.name : "Every device"} starts a new tunnel for this, so connections drop for a few seconds.`
        : "The tunnel keeps running, so connections stay up.";

  return (
    <form onSubmit={save} noValidate>
      {saved && !member && (
        <div role="status" className="note">
          <strong>Saved.</strong>{" "}
          {waiting
            ? `${waiting} of ${members.length} devices haven’t confirmed it yet.`
            : "All devices use it now."}
        </div>
      )}
      <section className="panel group">
        <h2>Connection</h2>
        {row(
          "relay_wake_minutes",
          "The relay may wake it every",
          "Longer saves battery, but a dead connection is noticed later.",
          "derp.derp_keepalive",
          <Choice
            label="The relay may wake it every"
            value={values.relay_wake_minutes}
            options={minutes([1, 5, 10, 30], values.relay_wake_minutes)}
            pick={(v) => set("relay_wake_minutes", v)}
          />,
        )}
        {row(
          "poll_minutes",
          "It asks the hub for changes every",
          "New devices and settings arrive this late at most.",
          "",
          <Choice
            label="It asks the hub for changes every"
            value={values.poll_minutes}
            options={minutes([1, 5, 15, 30], values.poll_minutes)}
            pick={(v) => set("poll_minutes", v)}
          />,
        )}
      </section>

      <section className="panel group">
        <h2>Names</h2>
        {row(
          "names",
          "Find devices by their names",
          `Programs can use ${member?.name ?? "laptop"}.${values.top_level_domain} instead of an address. Devices up to version 0.5.0 can’t do this.`,
          "",
          <Choice
            label="Find devices by their names"
            value={values.names}
            options={[
              [false, "Off"],
              [true, "On"],
            ]}
            pick={(v) => set("names", v)}
          />,
        )}
        {!member &&
          row(
            "top_level_domain",
            "Top-level domain",
            "What all names end with. Choose one that doesn’t exist on the internet: with com, no device could open websites that end with .com.",
            "",
            <input
              id="s-top_level_domain"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              aria-invalid={"top_level_domain" in wrong}
              aria-describedby={"top_level_domain" in wrong ? "e-top_level_domain" : undefined}
              value={values.top_level_domain}
              onChange={(e) =>
                set("top_level_domain", e.target.value.trim().replace(/^\./, "").toLowerCase())
              }
            />,
          )}
        {row(
          "dns_servers",
          "DNS servers for all other names",
          "Only phones use them, for websites and everything else on the internet. Whoever runs these servers sees what is looked up.",
          "",
          <input
            id="s-dns_servers"
            autoComplete="off"
            spellCheck={false}
            aria-invalid={"dns_servers" in wrong}
            aria-describedby={"dns_servers" in wrong ? "e-dns_servers" : undefined}
            value={typed.dns_servers ?? values.dns_servers.join(", ")}
            onChange={(e) => {
              const servers = parseServers(e.target.value);
              setTyped({ ...typed, dns_servers: e.target.value });
              setSaved(false);
              if (typeof servers !== "string") set("dns_servers", servers);
            }}
          />,
        )}
      </section>

      <section className="panel group">
        <h2>Log for reports</h2>
        {row(
          "log_level",
          "How much it writes down",
          "The last 2 hours are kept on the device and sent with a report of a problem. Debug explains the most, but writes several MB per hour, which wears out SD cards. Devices up to version 0.3.0 always use debug.",
          "",
          <Choice
            label="How much it writes down"
            value={values.log_level}
            options={LOG_LEVELS}
            pick={(v) => set("log_level", v)}
          />,
        )}
      </section>

      <section className="panel features">
        <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>
          <span>
            <span className="h2">libtelio features</span>
            <span className="help">{summary}</span>
          </span>
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
            <path d="M3 6l5 5 5-5" fill="none" stroke="currentColor" strokeWidth="2" />
          </svg>
        </button>
        {open && (
          <div className="group">
            <h3>When a device counts as busy</h3>
            {number(
              "upgrade_bytes_per_sec",
              "Go direct from",
              "Sent and received together, averaged over 10 seconds.",
              "direct.on_demand.upgrade_bytes_per_sec",
              "bytes per second",
            )}
            {number(
              "idle_bytes_per_sec",
              "Quiet below",
              "In between the two it stays on its current path.",
              "direct.on_demand.idle_bytes_per_sec",
              "bytes per second",
            )}
            {number(
              "idle_timeout_secs",
              "Back to the relay after being quiet for",
              "",
              "direct.on_demand.idle_timeout_secs",
              "seconds",
            )}
            <h3>Finding direct paths</h3>
            {row(
              "providers",
              "Look for addresses with",
              "STUN is needed behind most routers.",
              "direct.providers",
              <div className="boxes">
                {PROVIDERS.map(([provider, label]) => (
                  <label key={provider}>
                    <input
                      type="checkbox"
                      checked={values.providers.includes(provider)}
                      onChange={(e) =>
                        set(
                          "providers",
                          PROVIDERS.map(([p]) => p).filter((p) =>
                            p === provider ? e.target.checked : values.providers.includes(p),
                          ),
                        )
                      }
                    />
                    {label}
                  </label>
                ))}
              </div>,
            )}
            {number(
              "endpoint_interval_secs",
              "Look again every",
              "Only while a busy device is still on the relay.",
              "direct.endpoint_interval_secs",
              "seconds",
            )}
            <h3>Keeping connections open</h3>
            {number(
              "keepalive_direct_secs",
              "Direct paths",
              "A dead path is noticed after three times this.",
              "wireguard.persistent_keepalive.direct",
              "seconds",
            )}
            {number(
              "keepalive_relayed_secs",
              "Paths through the relay",
              "Not needed, and it wakes phones. Devices that are always direct have one anyway, to get started.",
              "wireguard.persistent_keepalive.proxying",
              "seconds",
              true,
            )}
            {number(
              "keepalive_stun_secs",
              "STUN server",
              "Not needed, and it wakes phones.",
              "wireguard.persistent_keepalive.stun",
              "seconds",
              true,
            )}
            {number(
              "relay_ping_secs",
              "Check of the relay connection",
              "After this much silence it asks whether the relay is still there. It doesn’t wake phones.",
              "derp.ping_interval",
              "seconds",
              true,
            )}
            {number(
              "relay_tcp_keepalive_secs",
              "The same with TCP",
              "Only while the check above is off, and for devices up to version 0.3.0.",
              "derp.tcp_keepalive",
              "seconds",
            )}
            <h3>Other</h3>
            {number(
              "wireguard_poll_ms",
              "Look at WireGuard’s state every",
              "Shorter notices changes sooner and uses more CPU.",
              "wireguard.polling.wireguard_polling_period",
              "milliseconds",
            )}
            {row(
              "multicast",
              "Multicast between devices",
              "Lets apps find each other, as in a local network. Every message goes to all devices.",
              "multicast",
              <Choice
                label="Multicast between devices"
                value={values.multicast}
                options={[
                  [false, "Off"],
                  [true, "On"],
                ]}
                pick={(v) => set("multicast", v)}
              />,
            )}
            {row(
              "extra",
              "More features",
              "Anything else libtelio knows, as JSON. It wins over the settings above.",
              "",
              <textarea
                id="s-extra"
                rows={4}
                spellCheck={false}
                placeholder={'{"link_detection": {"rtt_seconds": 15}}'}
                aria-invalid={"extra" in wrong}
                aria-describedby={"extra" in wrong ? "e-extra" : undefined}
                value={
                  typed.extra ??
                  (Object.keys(values.extra).length ? JSON.stringify(values.extra, null, 2) : "")
                }
                onChange={(e) => {
                  const extra = parseExtra(e.target.value);
                  // Kept as typed, or it would be formatted again with each letter
                  setTyped({ ...typed, extra: e.target.value });
                  if (typeof extra !== "string") set("extra", extra);
                }}
              />,
            )}
            <button
              type="button"
              className="text"
              aria-expanded={result}
              onClick={() => setResult(!result)}
            >
              {result ? "Hide the result" : "Show what libtelio gets"}
            </button>
            {result && checked && <pre>{JSON.stringify(checked.features, null, 2)}</pre>}
          </div>
        )}
      </section>

      <div className="actions">
        <button type="submit" className="primary" disabled={bad || !changed}>
          {member ? "Save" : "Save for all devices"}
        </button>
        {changed && (
          <button type="button" className="secondary" onClick={undo}>
            Undo changes
          </button>
        )}
        <span role="status" className={failure ? "wrong" : "help"}>
          {failure || note || (saved ? "Saved." : "")}
        </span>
      </div>
    </form>
  );
}
