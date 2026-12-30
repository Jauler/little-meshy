import { type FormEvent, useState } from "react";
import { type Data, memberPath, message, request } from "./api";
import { Choice } from "./SettingsForm";
import type {
  MemberInfo,
  MemberService,
  Offer,
  Restart,
  RuleChoice,
  Rules,
  ServiceChoice,
  ServiceOption,
} from "./types";

type Props = { data: Data; refresh: () => Promise<void> };
type Config = MemberService["config"];

/** One kind of service, as the devices describe it */
type Kind = { name: string; title: string; help: string; isSingle: boolean };

/** The name is all that is left when no device describes it any more */
export function kindOf(members: MemberInfo[], name: string): Kind {
  const all = members.flatMap((m) => m.services);
  const offer = all.find((s) => s.name === name && s.offer)?.offer;
  const { title = name, help = "", is_single: isSingle = false } = offer ?? {};
  return { name, title, help, isSingle };
}

function kinds(members: MemberInfo[]): Kind[] {
  const names = new Set(members.flatMap((m) => m.services.map((s) => s.name)));
  const all = [...names].map((name) => kindOf(members, name));
  return all.sort((a, b) => a.title.localeCompare(b.title));
}

/** Whether it needs a look, and what is going on */
export function usageText(member: MemberInfo, { usage }: MemberService): [boolean, string] {
  const when = member.on_relay ? "when it asks the hub next" : "when it’s back online";
  switch (usage.state) {
    case "off":
      return [false, "Off"];
    case "unknown":
      return [false, "On, but not heard from yet"];
    case "waiting":
      return [false, `Starts ${when}`];
    case "starting":
      return [false, "Starting"];
    case "ended":
      return [false, "Ended by itself"];
    case "refused":
      return [true, `Runs with the values from before: ${usage.problem}`];
    case "running":
      return [false, member.on_relay ? "Running" : "On, but the device is offline"];
    case "stopping":
      return [false, `Stops ${when}`];
    case "failed":
      return [true, `Doesn’t run: ${usage.problem}`];
    case "gone":
      return [true, "On, but the device doesn’t offer it any more"];
  }
}

function choose(member: MemberInfo, service: string, choice: ServiceChoice) {
  return request("PUT", `${memberPath(member.key)}/services/${service}`, choice);
}

function Field(props: {
  id: string;
  option: ServiceOption;
  value: unknown;
  set: (value: unknown) => void;
}) {
  const { id, option, value, set } = props;
  switch (option.kind) {
    case "number":
      return (
        <div className="number">
          <input
            id={id}
            type="number"
            required
            min={option.min}
            max={option.max}
            value={String(value)}
            onChange={(e) => set(e.target.value === "" ? "" : Number(e.target.value))}
          />
          <span>{option.unit}</span>
        </div>
      );
    case "switch":
      return (
        <Choice
          label={option.label}
          value={value === true}
          options={[
            [false, "Off"],
            [true, "On"],
          ]}
          pick={set}
        />
      );
    case "choice":
      return (
        <select id={id} value={String(value)} onChange={(e) => set(e.target.value)}>
          {option.choices.map((c) => (
            <option key={c.value} value={c.value}>
              {c.label}
            </option>
          ))}
        </select>
      );
    case "text":
      return (
        <input
          id={id}
          type="text"
          maxLength={option.max_length}
          value={String(value)}
          onChange={(e) => set(e.target.value)}
        />
      );
  }
}

const NO_RULES: RuleChoice = {
  restart: null,
  restart_every_hours: null,
  wait_secs: null,
  longest_wait_secs: null,
  start_secs: null,
  stop_secs: null,
};

const RESTARTS: [Restart, string][] = [
  ["failure", "After a failure"],
  ["always", "Always"],
  ["never", "Never"],
];

const TIMES: { name: Exclude<keyof Rules, "restart">; label: string; help: string; unit: string; min: number; max: number }[] = [
  { name: "restart_every_hours", label: "Also restart every", help: "0 means that it runs as long as it works.", unit: "hours", min: 0, max: 8760 },
  { name: "wait_secs", label: "Wait before a restart", help: "Twice as long after each further failure.", unit: "seconds", min: 1, max: 86400 },
  { name: "longest_wait_secs", label: "Longest wait", help: "", unit: "seconds", min: 1, max: 86400 },
  { name: "start_secs", label: "Time to start", help: "Also for using new values. After that it counts as failed.", unit: "seconds", min: 1, max: 3600 },
  { name: "stop_secs", label: "Time to stop", help: "After that it’s ended by force.", unit: "seconds", min: 1, max: 300 },
];

/** The service suggests these, and what is chosen here wins */
function RuleFields(props: {
  id: string;
  defaults: Rules;
  rules: RuleChoice;
  set: (rules: RuleChoice) => void;
}) {
  const { id, defaults, rules, set } = props;
  const change = <K extends keyof Rules>(name: K, value: Rules[K] | "") =>
    set({ ...rules, [name]: value === defaults[name] ? null : value });
  return (
    <details>
      <summary>Restarting</summary>
      <div className="setting">
        <div>
          <strong>Restart it</strong>
          <span className="help">“Always” is also when it ended without an error.</span>
        </div>
        <div className="control">
          <Choice
            label="Restart it"
            value={rules.restart ?? defaults.restart}
            options={RESTARTS}
            pick={(value) => change("restart", value)}
          />
        </div>
      </div>
      {TIMES.map(({ name, label, help, unit, min, max }) => (
        <div key={name} className="setting">
          <div>
            <label htmlFor={`${id}-${name}`}>{label}</label>
            <span className="help">{help}</span>
          </div>
          <div className="control">
            <div className="number">
              <input
                id={`${id}-${name}`}
                type="number"
                required
                min={min}
                max={max}
                value={String(rules[name] ?? defaults[name])}
                onChange={(e) => change(name, e.target.value === "" ? "" : Number(e.target.value))}
              />
              <span>{unit}</span>
            </div>
          </div>
        </div>
      ))}
    </details>
  );
}

/** Made from what the device says about its options */
function Options(props: {
  member: MemberInfo;
  service: MemberService;
  offer: Offer;
  refresh: () => Promise<void>;
}) {
  const { member, service, offer, refresh } = props;
  const { options } = offer;
  const [edited, setEdited] = useState<{ values: Config; rules: RuleChoice } | null>(null);
  const [failure, setFailure] = useState("");
  const usable = Object.entries(service.config).filter(([n]) => !service.unusable.includes(n));
  const saved = { values: Object.fromEntries(usable) as Config, rules: service.rules };
  const { values, rules } = edited ?? saved;
  const labels = service.unusable.map((n) => options.find((o) => o.name === n)?.label ?? n);

  const save = async (event: FormEvent) => {
    event.preventDefault();
    try {
      await choose(member, service.name, { enabled: service.enabled, config: values, rules });
      await refresh();
      setEdited(null);
      setFailure("");
    } catch (e) {
      setFailure(message(e));
    }
  };
  const edit = (change: Partial<typeof saved>) => {
    setEdited({ values, rules, ...change });
    setFailure("");
  };
  const differs =
    options.some((o) => o.name in values && values[o.name] !== o.default) ||
    Object.values(rules).some((rule) => rule !== null);
  return (
    <form className="options" onSubmit={save}>
      {labels.length > 0 && (
        <div className="note">
          What was chosen for {labels.join(", ")} doesn’t work with this version of the device any
          more, so it uses the default.
        </div>
      )}
      <div>
        {options.map((option) => {
          const id = `o-${member.name}-${service.name}-${option.name}`;
          return (
            <div key={option.name} className="setting">
              <div>
                {option.kind === "switch" ? (
                  <strong>{option.label}</strong>
                ) : (
                  <label htmlFor={id}>{option.label}</label>
                )}
                <span className="help">{option.help}</span>
              </div>
              <div className="control">
                <Field
                  id={id}
                  option={option}
                  value={values[option.name] ?? option.default}
                  set={(value) => edit({ values: { ...values, [option.name]: value } })}
                />
              </div>
            </div>
          );
        })}
      </div>
      <RuleFields
        id={`r-${member.name}-${service.name}`}
        defaults={offer.rules}
        rules={rules}
        set={(rules) => edit({ rules })}
      />
      <div className="actions">
        <button type="submit" className="primary" disabled={!edited}>
          Save
        </button>
        {edited && (
          <button type="button" className="secondary" onClick={() => setEdited(null)}>
            Undo changes
          </button>
        )}
        {differs && (
          <button type="button" className="text" onClick={() => edit({ values: {}, rules: NO_RULES })}>
            Use the defaults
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

/** One service on one device. `heading` is what tells it apart from the ones next to it. */
function Row(props: {
  heading: string;
  help?: string;
  kind: Kind;
  member: MemberInfo;
  service: MemberService;
  members: MemberInfo[];
  refresh: () => Promise<void>;
}) {
  const { heading, help, kind, member, service, members, refresh } = props;
  const [open, setOpen] = useState(false);
  const [asking, setAsking] = useState(false);
  const [failure, setFailure] = useState("");
  const { offer } = service;
  const [bad, text] = usageText(member, service);
  const runsOn = (m: MemberInfo) => m.services.some((s) => s.name === service.name && s.enabled);
  const other = kind.isSingle ? members.find((m) => m !== member && runsOn(m)) : undefined;

  const turn = async (enabled: boolean) => {
    setAsking(false);
    // What doesn't fit any more would be refused
    const config = Object.fromEntries(
      Object.entries(service.config).filter(([name]) => !service.unusable.includes(name)),
    );
    try {
      await choose(member, service.name, { enabled, config, rules: service.rules });
      await refresh();
      setFailure("");
    } catch (e) {
      setFailure(message(e));
    }
  };
  return (
    <li>
      <div className="service">
        <div>
          <strong>{heading}</strong>
          {help && <span className="help">{help}</span>}
          <span className={bad ? "state wrong" : "state"}>
            {text}
            {service.restarts > 0 &&
              `, restarted ${service.restarts === 1 ? "once" : `${service.restarts} times`}`}
            {service.status && `, ${service.status}`}
          </span>
        </div>
        <div className="actions">
          {offer && (
            <button
              type="button"
              className="text"
              aria-expanded={open}
              aria-label={`Options of ${heading}`}
              onClick={() => setOpen(!open)}
            >
              {open ? "Hide options" : "Options"}
            </button>
          )}
          {service.enabled ? (
            <button
              type="button"
              className="secondary"
              aria-label={`Turn off ${heading}`}
              onClick={() => turn(false)}
            >
              Turn off
            </button>
          ) : (
            <button
              type="button"
              className="secondary"
              aria-label={`Turn on ${heading}`}
              disabled={!service.offer}
              onClick={() => (other ? setAsking(true) : turn(true))}
            >
              Turn on
            </button>
          )}
        </div>
      </div>
      {asking && other && (
        <div role="alert" className="note">
          <strong>
            Move “{kind.title}” from {other.name} to {member.name}?
          </strong>{" "}
          Only one device can do this. What {other.name} has stored for it stays there.
          <div className="actions">
            <button type="button" className="primary" onClick={() => turn(true)}>
              Move it
            </button>
            <button type="button" className="secondary" onClick={() => setAsking(false)}>
              Keep it on {other.name}
            </button>
          </div>
        </div>
      )}
      {failure && (
        <div role="alert" className="wrong">
          {failure}
        </div>
      )}
      {open && offer && (
        <Options member={member} service={service} offer={offer} refresh={refresh} />
      )}
    </li>
  );
}

export function Services({ data: { members }, refresh }: Props) {
  const all = kinds(members);
  return (
    <>
      <header>
        <h1>Services</h1>
        <p className="intro">
          What devices can do for the others. They tell the hub what they offer, and here you choose
          what runs. Changes arrive when a device asks the hub next.
        </p>
      </header>
      {all.length === 0 && <div className="empty">No device offers any services yet.</div>}
      {all.map((kind) => (
        <section key={kind.name} aria-labelledby={`service-${kind.name}`}>
          <div>
            <h2 id={`service-${kind.name}`}>{kind.title}</h2>
            <p className="help">
              {kind.help}
              {kind.isSingle && " It runs on one device at a time."}
            </p>
          </div>
          <ul className="panel services">
            {members.flatMap((member) =>
              member.services
                .filter((s) => s.name === kind.name)
                .map((service) => (
                  <Row
                    key={member.key}
                    heading={member.name}
                    kind={kind}
                    member={member}
                    service={service}
                    members={members}
                    refresh={refresh}
                  />
                )),
            )}
          </ul>
        </section>
      ))}
    </>
  );
}

export function DeviceServices({ data, member, refresh }: Props & { member: MemberInfo }) {
  const { members } = data;
  if (member.services.length === 0) {
    return <div className="empty">{member.name} doesn’t offer any services.</div>;
  }
  return (
    <ul className="panel services">
      {member.services.map((service) => {
        const kind = kindOf(members, service.name);
        return (
          <Row
            key={service.name}
            heading={kind.title}
            help={kind.help}
            kind={kind}
            member={member}
            service={service}
            members={members}
            refresh={refresh}
          />
        );
      })}
    </ul>
  );
}
