import { useCallback, useEffect, useState } from "react";
import { sentence } from "./text";
import type { HubInfo, MemberInfo, OpenInvite, RouteInfo, Settings } from "./types";

/** Everything the pages show. Always from one moment, so that parts fit together. */
export type Data = {
  hub: HubInfo;
  members: MemberInfo[];
  invites: OpenInvite[];
  settings: Settings;
  routes: RouteInfo[];
};

const REFRESH_MS = 10_000;

/** Fails with the hub's own explanation, so it can be shown as it is */
export async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const init: RequestInit = { method, headers: { "x-meshy": "1" } };
  if (body !== undefined) {
    init.headers = { "x-meshy": "1", "content-type": "application/json" };
    init.body = JSON.stringify(body);
  }
  const answer = await fetch(`v1/${path}`, init);
  if (!answer.ok) {
    const problem = await answer.json().catch(() => null);
    throw new Error(problem?.detail ?? `The hub answered with ${answer.status}.`);
  }
  return answer.status === 204 ? (undefined as T) : await answer.json();
}

/** Keys are standard base64, which doesn't fit in addresses */
export function urlKey(key: string): string {
  return key.replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

export function memberPath(key: string): string {
  return `members/${urlKey(key)}`;
}

export function message(error: unknown): string {
  return sentence(error instanceof Error ? error.message : String(error));
}

export function useData() {
  const [data, setData] = useState<Data | null>(null);
  const [failure, setFailure] = useState("");

  const refresh = useCallback(async () => {
    try {
      const [hub, members, invites, settings, routes] = await Promise.all([
        request<HubInfo>("GET", "hub"),
        request<MemberInfo[]>("GET", "members"),
        request<OpenInvite[]>("GET", "invites"),
        request<Settings>("GET", "settings"),
        request<RouteInfo[]>("GET", "routes"),
      ]);
      setData({ hub, members, invites, settings, routes });
      setFailure("");
    } catch (error) {
      setFailure(message(error));
    }
  }, []);

  useEffect(() => {
    const ifVisible = () => {
      if (!document.hidden) void refresh();
    };
    void refresh();
    const timer = setInterval(ifVisible, REFRESH_MS);
    document.addEventListener("visibilitychange", ifVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", ifVisible);
    };
  }, [refresh]);

  return { data, failure, refresh };
}
