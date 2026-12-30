import { useState } from "react";
import { type Data, memberPath, message, request, urlKey } from "./api";
import { Choice } from "./SettingsForm";
import type { Direct, MemberInfo } from "./types";

export const DIRECT: Record<Direct, string> = {
  busy: "When busy",
  always: "Always",
  never: "Never",
};
const HELP: Record<Direct, string> = {
  busy: "",
  always: "Small packets keep the path open, which uses a phone’s battery.",
  never: "Everything between them goes through the relay.",
};
const OPTIONS = Object.entries(DIRECT) as [Direct, string][];

export const directOf = (from: MemberInfo, to: MemberInfo): Direct => from.direct[to.key] ?? "busy";

type Props = { member: MemberInfo; data: Data; refresh: () => Promise<void> };

/** When this device goes direct to each of the others. Saved at once, as nothing is interrupted. */
export function DirectPaths({ member, data, refresh }: Props) {
  // What was picked, until the hub has it
  const [picked, setPicked] = useState<Record<string, Direct>>({});
  const [failure, setFailure] = useState<{ key: string; text: string } | null>(null);
  const others = data.members.filter((m) => m.key !== member.key);

  const pick = async (key: string, direct: Direct) => {
    setPicked((all) => ({ ...all, [key]: direct }));
    setFailure(null);
    try {
      await request("PUT", `${memberPath(member.key)}/direct/${urlKey(key)}`, { direct });
      await refresh();
    } catch (e) {
      setFailure({ key, text: message(e) });
    }
    setPicked(({ [key]: _, ...rest }) => rest);
  };

  return (
    <section className="panel group">
      <h2>Direct paths</h2>
      <p className="help">
        When busy, two devices go direct while there is traffic, and otherwise rest on the relay.
        What you choose here counts for both ends and is saved at once.
      </p>
      {others.length === 0 && <p>There are no other devices yet.</p>}
      {others.map((other) => {
        const direct = picked[other.key] ?? directOf(member, other);
        return (
          <div className="setting" key={other.key}>
            <div>
              <strong>{other.name}</strong>
              {HELP[direct] && <div className="help">{HELP[direct]}</div>}
            </div>
            <div className="control">
              <Choice
                label={`Direct paths to ${other.name}`}
                value={direct}
                options={OPTIONS}
                pick={(value) => value !== direct && pick(other.key, value)}
              />
              {failure?.key === other.key && (
                <div role="alert" className="wrong">
                  {failure.text}
                </div>
              )}
            </div>
          </div>
        );
      })}
    </section>
  );
}
