import { useEffect, useState } from "react";
import { useData } from "./api";
import { DevicePage } from "./DevicePage";
import { Invites } from "./Invites";
import { Overview } from "./Overview";
import { Routes } from "./Routes";
import { Services } from "./Services";
import { SettingsForm } from "./SettingsForm";
import { applyTheme, savedTheme, type Theme } from "./theme";

const NEXT: Record<Theme, Theme> = { auto: "light", light: "dark", dark: "auto" };
const THEMES = { auto: "like the system", light: "light", dark: "dark" };

/** After the #, so the hub always serves the same page and going back works */
function useRoute(): string[] {
  const read = () => location.hash.replace(/^#?\/?/, "").split("/");
  const [route, setRoute] = useState(read);
  useEffect(() => {
    const changed = () => {
      setRoute(read());
      scrollTo(0, 0);
    };
    addEventListener("hashchange", changed);
    return () => removeEventListener("hashchange", changed);
  }, []);
  return route;
}

export function Dot({ on }: { on: boolean }) {
  return <span aria-hidden="true" className={on ? "dot on" : "dot"} />;
}

export function App() {
  const { data, failure, refresh } = useData();
  const [theme, setTheme] = useState(savedTheme);
  const [page = "", name, tab] = useRoute();

  if (!data) {
    return <p className="loading">{failure ? `Can’t reach the hub: ${failure}` : "Loading…"}</p>;
  }
  const { hub, members, invites, settings } = data;
  const member = page === "devices" ? members.find((m) => m.name === name) : undefined;
  const link = (to: string, on: boolean) => ({
    href: `#/${to}`,
    "aria-current": on ? ("page" as const) : undefined,
  });
  const change = () => {
    applyTheme(NEXT[theme]);
    setTheme(NEXT[theme]);
  };

  return (
    <div className="app">
      <nav className="side" aria-label="Main">
        <div className="brand">
          <div>meshy</div>
          <small className="wide">{new URL(hub.url).host}</small>
        </div>
        <a {...link("", page === "")}>Overview</a>
        <a {...link("invites", page === "invites")}>
          Invites <small>{invites.length || ""}</small>
        </a>
        <a {...link("services", page === "services")}>Services</a>
        <a {...link("routes", page === "routes")}>Routes</a>
        <a {...link("settings", page === "settings")}>Settings</a>
        {members.length > 0 && <div className="wide heading">Devices</div>}
        {members.map((m) => (
          <a key={m.key} className="wide device" {...link(`devices/${m.name}`, m === member)}>
            <Dot on={m.on_relay} />
            <span>{m.name}</span>
          </a>
        ))}
        <button type="button" className="wide theme" onClick={change}>
          Colours: {THEMES[theme]}
        </button>
      </nav>
      <main>
        {failure && (
          <div role="alert" className="note bad">
            <strong>The hub doesn’t answer,</strong> so this may be outdated. {failure}
          </div>
        )}
        {page === "" && <Overview data={data} />}
        {page === "invites" && <Invites data={data} refresh={refresh} />}
        {page === "services" && <Services data={data} refresh={refresh} />}
        {page === "routes" && <Routes data={data} refresh={refresh} />}
        {page === "settings" && (
          <>
            <header>
              <h1>Settings for all devices</h1>
              <p className="intro">
                Each device uses these unless its own page says otherwise. Battery settings only
                help when all devices share them, because every device can wake the others.
              </p>
            </header>
            <SettingsForm all={settings} members={members} refresh={refresh} />
          </>
        )}
        {page === "devices" && member && (
          <DevicePage
            key={member.key}
            member={member}
            data={data}
            tab={tab === "settings" || tab === "services" ? tab : "monitoring"}
            refresh={refresh}
          />
        )}
        {(page === "devices" ? !member : !["", "invites", "services", "routes", "settings"].includes(page)) && (
          <>
            <h1>Not found</h1>
            <p className="intro">
              {page === "devices" ? "There is no device with this name." : "There is no such page."}{" "}
              <a href="#/">Go to the overview</a>
            </p>
          </>
        )}
      </main>
    </div>
  );
}
