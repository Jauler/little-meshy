import { type FormEvent, useState } from "react";
import { type Data, memberPath, message, request } from "./api";
import { Choice } from "./SettingsForm";
import type {
  MemberInfo,
  MemberService,
  ServiceChoice,
  ServiceInfo,
  ServiceOption,
  ServiceType,
} from "./types";

type Props = { data: Data; refresh: () => Promise<void> };
type Config = MemberService["config"];

export const SERVICES: Record<ServiceType, { title: string; help: string }> = {
  logs: {
    title: "Log collector",
    help: "Keeps the logs that devices send when a connection fails, to find the cause later.",
  },
};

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

function choose(member: MemberInfo, service: ServiceType, choice: ServiceChoice) {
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

/** Made from what the device says about its options */
function Options(props: {
  member: MemberInfo;
  service: MemberService;
  options: ServiceOption[];
  refresh: () => Promise<void>;
}) {
  const { member, service, options, refresh } = props;
  const [edited, setEdited] = useState<Config | null>(null);
  const [failure, setFailure] = useState("");
  const usable = Object.entries(service.config).filter(([n]) => !service.unusable.includes(n));
  const values: Config = edited ?? Object.fromEntries(usable);
  const labels = service.unusable.map((n) => options.find((o) => o.name === n)?.label ?? n);

  const save = async (event: FormEvent) => {
    event.preventDefault();
    try {
      await choose(member, service.type, { enabled: service.enabled, config: values });
      await refresh();
      setEdited(null);
      setFailure("");
    } catch (e) {
      setFailure(message(e));
    }
  };
  const edit = (config: Config) => {
    setEdited(config);
    setFailure("");
  };
  const differs = options.some((o) => o.name in values && values[o.name] !== o.default);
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
          const id = `o-${member.name}-${service.type}-${option.name}`;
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
                  set={(value) => edit({ ...values, [option.name]: value })}
                />
              </div>
            </div>
          );
        })}
      </div>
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
          <button type="button" className="text" onClick={() => edit({})}>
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
  info: ServiceInfo;
  member: MemberInfo;
  service: MemberService;
  members: MemberInfo[];
  refresh: () => Promise<void>;
}) {
  const { heading, help, info, member, service, members, refresh } = props;
  const [open, setOpen] = useState(false);
  const [asking, setAsking] = useState(false);
  const [failure, setFailure] = useState("");
  const { title } = SERVICES[service.type];
  const options = service.offer?.options ?? [];
  const [bad, text] = usageText(member, service);
  const runsOn = (m: MemberInfo) => m.services.some((s) => s.type === service.type && s.enabled);
  const other = info.single ? members.find((m) => m !== member && runsOn(m)) : undefined;

  const turn = async (enabled: boolean) => {
    setAsking(false);
    // What doesn't fit any more would be refused
    const config = Object.fromEntries(
      Object.entries(service.config).filter(([name]) => !service.unusable.includes(name)),
    );
    try {
      await choose(member, service.type, { enabled, config });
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
            {service.summary && `, ${service.summary}`}
          </span>
        </div>
        <div className="actions">
          {options.length > 0 && (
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
            Move the {title.toLowerCase()} from {other.name} to {member.name}?
          </strong>{" "}
          Only one device can do this. What {other.name} has collected so far stays there.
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
      {open && options.length > 0 && (
        <Options member={member} service={service} options={options} refresh={refresh} />
      )}
    </li>
  );
}

export function Services({ data: { hub, members }, refresh }: Props) {
  return (
    <>
      <header>
        <h1>Services</h1>
        <p className="intro">
          What devices can do for the others. They tell the hub what they offer, and here you choose
          what runs. Changes arrive when a device asks the hub next.
        </p>
      </header>
      {hub.services.map((info) => {
        const { title, help } = SERVICES[info.type];
        const rows = members.flatMap((member) =>
          member.services.filter((s) => s.type === info.type).map((service) => ({ member, service })),
        );
        return (
          <section key={info.type} aria-labelledby={`service-${info.type}`}>
            <div>
              <h2 id={`service-${info.type}`}>{title}</h2>
              <p className="help">
                {help}
                {info.single && " It runs on one device at a time."}
              </p>
            </div>
            {rows.length > 0 ? (
              <ul className="panel services">
                {rows.map(({ member, service }) => (
                  <Row
                    key={member.key}
                    heading={member.name}
                    info={info}
                    member={member}
                    service={service}
                    members={members}
                    refresh={refresh}
                  />
                ))}
              </ul>
            ) : (
              <div className="empty">No device offers this yet.</div>
            )}
          </section>
        );
      })}
    </>
  );
}

export function DeviceServices({ data, member, refresh }: Props & { member: MemberInfo }) {
  const { hub, members } = data;
  const rows = hub.services.flatMap((info) =>
    member.services.filter((s) => s.type === info.type).map((service) => ({ info, service })),
  );
  if (rows.length === 0) {
    return <div className="empty">{member.name} doesn’t offer any services.</div>;
  }
  return (
    <ul className="panel services">
      {rows.map(({ info, service }) => (
        <Row
          key={info.type}
          heading={SERVICES[info.type].title}
          help={SERVICES[info.type].help}
          info={info}
          member={member}
          service={service}
          members={members}
          refresh={refresh}
        />
      ))}
    </ul>
  );
}
