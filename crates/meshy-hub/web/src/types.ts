// Generated from the Rust types by ./dev types

export type Direct = "busy" | "always" | "never";

export type Provider = "local" | "stun" | "upnp";

export type LogLevel = "debug" | "info" | "warn";

export type Settings = { 
/**
 * How often the relay may wake the device
 */
relay_wake_minutes: number, 
/**
 * How often the device asks the hub for changes
 */
poll_minutes: number, 
/**
 * Devices up to version 0.3.0 always use debug
 */
log_level: LogLevel, 
/**
 * Whether devices are found by their names
 */
names: boolean, 
/**
 * What these names end with. It has to be the same everywhere, see [`ONLY_FOR_ALL`].
 */
top_level_domain: string, 
/**
 * Who phones ask for all other names
 */
dns_servers: Array<string>, providers: Array<Provider>, endpoint_interval_secs: number, upgrade_bytes_per_sec: number, idle_bytes_per_sec: number, idle_timeout_secs: number, keepalive_direct_secs: number, 
/**
 * 0 turns it off, except for peers with [`Direct::Always`]
 */
keepalive_relayed_secs: number, 
/**
 * 0 turns it off
 */
keepalive_stun_secs: number, 
/**
 * After how much silence the device asks the relay whether it's still there. 0 turns it
 * off, and TCP keepalives on.
 */
relay_ping_secs: number, 
/**
 * Only used by devices that don't ping, which includes all up to version 0.3.0
 */
relay_tcp_keepalive_secs: number, wireguard_poll_ms: number, multicast: boolean, 
/**
 * Any other features. They win over the ones above.
 */
extra: Record<string, unknown>, };

export type Link = "offline" | "idle" | "relay" | "direct";

export type Bytes = { sent: number, received: number, };

export type HubInfo = { version: string, url: string, 
/**
 * Times are only compared with this one, so that other clocks may be wrong
 */
now: number, started_at: number, };

export type SettingsUse = { "state": "unknown" } | { "state": "waiting" } | { "state": "applied" } | { "state": "refused", problem: string, };

export type PeerLink = { key: string, link: Link, 
/**
 * Where packets go. Only known for direct links.
 */
endpoint: string | null, 
/**
 * The average since an earlier report, per second
 */
speed: Bytes | null, };

export type Links = { reported_at: number, 
/**
 * Over how many seconds speeds were measured. `None` if they aren't known yet.
 */
measured_secs: number | null, peers: Array<PeerLink>, };

export type ServiceName = string;

export type Choice = { value: string, label: string, };

export type Kind = { "kind": "number", min: number, max: number, unit: string, default: number, } | { "kind": "switch", default: boolean, } | { "kind": "choice", choices: Array<Choice>, default: string, } | { "kind": "text", 
/**
 * In characters
 */
max_length: number, default: string, };

export type ServiceOption = { name: string, label: string, help: string, } & ({ "kind": "number", min: number, max: number, unit: string, default: number, } | { "kind": "switch", default: boolean, } | { "kind": "choice", choices: Array<Choice>, default: string, } | { "kind": "text", 
/**
 * In characters
 */
max_length: number, default: string, });

export type Restart = "failure" | "always" | "never";

export type Rules = { restart: Restart, 
/**
 * Also restarts it while it works, unless this is 0
 */
restart_every_hours: number, 
/**
 * Before the first restart. Each further one waits twice as long.
 */
wait_secs: number, longest_wait_secs: number, 
/**
 * How long it may take to get ready or to reload
 */
start_secs: number, stop_secs: number, };

export type RuleChoice = { restart: Restart | null, restart_every_hours: number | null, wait_secs: number | null, longest_wait_secs: number | null, start_secs: number | null, stop_secs: number | null, };

export type Offer = { name: ServiceName, title: string, help: string, 
/**
 * Whether it only makes sense on one device at a time
 */
is_single: boolean, 
/**
 * Whether it can take another config while it runs
 */
can_reload: boolean, options: Array<ServiceOption>, 
/**
 * The admin can override each
 */
rules: Rules, };

export type ServiceUse = { "state": "off" } | { "state": "unknown" } | { "state": "waiting" } | { "state": "starting" } | { "state": "running" } | { "state": "refused", problem: string, } | { "state": "ended" } | { "state": "stopping" } | { "state": "failed", problem: string, } | { "state": "gone" };

export type MemberService = { name: ServiceName, 
/**
 * `None` if the device doesn't offer it any more
 */
offer: Offer | null, enabled: boolean, 
/**
 * Where it differs from the defaults
 */
config: Record<string, unknown>, rules: RuleChoice, 
/**
 * Names of values that don't fit any more, so the defaults are used
 */
unusable: Array<string>, usage: ServiceUse, 
/**
 * Since it was turned on
 */
restarts: number, 
/**
 * What it says about itself, may be empty
 */
status: string, };

export type ServiceChoice = { enabled: boolean, 
/**
 * Options that are missing get their default
 */
config: Record<string, unknown>, 
/**
 * What is missing is up to the service
 */
rules: RuleChoice, };

export type MemberInfo = { name: string, ip: string, key: string, joined_at: number, 
/**
 * `None` if it didn't ask for anything since the hub started
 */
last_seen: number | null, 
/**
 * `None` if it didn't ask for anything since the hub started
 */
version: string | null, 
/**
 * Connected to the relay at this moment
 */
on_relay: boolean, overrides: Partial<Settings>, 
/**
 * When it uses direct paths to others, by their keys. Those that aren't in here do it
 * while there is traffic. It's always the same at the other end.
 */
direct: Record<string, Direct>, 
/**
 * Counts for `overrides`, `direct` and routes
 */
applied: SettingsUse, 
/**
 * `None` if it hasn't said since the hub started
 */
links: Links | null, services: Array<MemberService>, 
/**
 * Whether others can reach networks through it
 */
can_route: boolean, };

export type Paths = { direct: Bytes, relayed: Bytes, };

export type DeviceTraffic = { key: string, 
/**
 * The highest speed, per second
 */
peak: Bytes, direct: Bytes, relayed: Bytes, };

export type PairTraffic = { member: string, key: string, 
/**
 * The highest speed, per second
 */
peak: Bytes, direct: Bytes, relayed: Bytes, };

export type History = { 
/**
 * When the first step begins
 */
from: number, 
/**
 * Length of a step in seconds
 */
step: number, 
/**
 * The last step isn't over yet
 */
steps: Array<Paths>, 
/**
 * All members, or the ones that a single member exchanged something with, as it sees it
 */
devices: Array<DeviceTraffic>, };

export type SetDirect = { direct: Direct, };

export type RouteInfo = { id: number, network: string, gateway: string, 
/**
 * `None` for all, also those that join later
 */
devices: string[] | null, 
/**
 * The gateway has no route to it, except the one to the internet
 */
unknown: boolean, 
/**
 * Why the gateway lets nobody through
 */
problem: string | null, 
/**
 * Devices that don't use it, as they have routes of their own, by their keys. Those
 * routes may be for only a part of the network.
 */
hidden: Record<string, string[]>, };

export type RouteChoice = { 
/**
 * Or a single address
 */
network: string, gateway: string, 
/**
 * `None` for all. Not optional, as forgetting it would let everyone in.
 */
devices: string[] | null, };

export type NewInvite = { name: string, 
/**
 * How long it can be used, at most a week. Without it, as set for the hub.
 */
hours: number | null, };

export type OpenInvite = { id: string, name: string, ip: string, expires_at: number, };

export type Drawing = { 
/**
 * Width and height, including the margin
 */
size: number, path: string, };

export type CreatedInvite = { 
/**
 * The text form of [`Invite`]. Only shown here, as the hub doesn't keep it.
 */
token: string, qr: Drawing, id: string, name: string, ip: string, expires_at: number, };

export type Draft = { 
/**
 * Whose they are, or nothing for the ones for all
 */
member: string | null, values: Partial<Settings>, };

export type Checked = { 
/**
 * What has to be corrected, by the name of the value
 */
problems: Partial<Record<keyof Settings, string>>, 
/**
 * What libtelio would get
 */
features: unknown, 
/**
 * Whether devices have to start a new tunnel for it
 */
new_tunnel: boolean, };
