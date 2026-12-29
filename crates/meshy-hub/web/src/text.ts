import type { MemberInfo } from "./types";

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;

/** 3 days, 5 hours, 1 minute */
export function span(seconds: number): string {
  if (seconds >= 48 * 3600) return plural(Math.floor(seconds / 86400), "day");
  if (seconds >= 3600) return plural(Math.round(seconds / 3600), "hour");
  if (seconds >= 60) return plural(Math.floor(seconds / 60), "minute");
  return "less than a minute";
}

/** The hub's messages start small, as they also end up in the middle of log lines */
export function sentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1) + (/[.!?]$/.test(text) ? "" : ".");
}

export function seen(member: MemberInfo, now: number): string {
  if (member.last_seen === null) return "not heard from since the hub started";
  const ago = Math.max(0, now - member.last_seen);
  const when = ago < 60 ? "just now" : `${span(ago)} ago`;
  return member.on_relay ? `seen ${when}` : `last seen ${when}`;
}

export function settingsState(member: MemberInfo): string {
  switch (member.applied.state) {
    case "applied":
      return "In use";
    case "waiting":
      return "Waiting for it";
    case "refused":
      return "Couldn’t be used";
    case "unknown":
      return "Not reported";
  }
}

export function date(seconds: number): string {
  const format: Intl.DateTimeFormatOptions = { day: "numeric", month: "short", year: "numeric" };
  return new Date(seconds * 1000).toLocaleDateString("en-GB", format);
}
