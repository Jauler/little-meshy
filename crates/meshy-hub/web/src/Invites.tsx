import { type FormEvent, useRef, useState } from "react";
import { type Data, message, request } from "./api";
import { span } from "./text";
import type { CreatedInvite, NewInvite, OpenInvite } from "./types";

const HINT = "Lowercase letters, digits and hyphens. Other devices reach it by this name.";

function Created({ invite, now }: { invite: CreatedInvite; now: number }) {
  const box = useRef<HTMLTextAreaElement>(null);
  const [copied, setCopied] = useState("Copy code");
  const copy = async () => {
    box.current?.select();
    try {
      await navigator.clipboard.writeText(invite.token);
      setCopied("Copied");
    } catch {
      setCopied("Selected, press Ctrl+C");
    }
  };
  const { size, path } = invite.qr;
  return (
    <section aria-label="New invite" className="created">
      <div className="code">
        <svg viewBox={`0 0 ${size} ${size}`} role="img" aria-label="QR code of the invite">
          <path d={path} shapeRendering="crispEdges" />
        </svg>
      </div>
      <div className="how">
        <div>
          <h2>{invite.name} can join now</h2>
          <p>
            It gets {invite.ip}. The invite works once, for {span(invite.expires_at - now)}.
          </p>
        </div>
        <div>
          <strong>Phone:</strong> scan the code with the camera. It opens in the meshy app.
        </div>
        <label htmlFor="token">
          <strong>Computer:</strong> run <code>sudo meshy join</code> and paste this code:
        </label>
        <textarea id="token" ref={box} readOnly rows={3} value={invite.token} />
        <div className="actions">
          <button type="button" onClick={copy}>
            {copied}
          </button>
          <small role="status">Shown only now. The hub doesn’t keep it.</small>
        </div>
      </div>
    </section>
  );
}

export function Invites({ data, refresh }: { data: Data; refresh: () => Promise<void> }) {
  const { hub, invites, members } = data;
  const [name, setName] = useState("");
  const [hours, setHours] = useState(24);
  const [error, setError] = useState("");
  const [created, setCreated] = useState<CreatedInvite | null>(null);
  // It shows up under its name only after it used the invite
  const joined = created && members.find((m) => m.name === created.name);
  const cancelled = created && !joined && !invites.some((i) => i.id === created.id);

  const create = async (event: FormEvent) => {
    event.preventDefault();
    const body: NewInvite = { name: name.trim(), hours };
    try {
      const invite = await request<CreatedInvite>("POST", "invites", body);
      // The list first, or the new invite would look cancelled for a moment
      await refresh();
      setCreated(invite);
      setName("");
      setError("");
    } catch (e) {
      setError(message(e));
    }
  };
  const cancel = async (invite: OpenInvite) => {
    try {
      await request("DELETE", `invites/${invite.id}`);
      setError("");
    } catch (e) {
      setError(message(e));
    }
    await refresh();
  };

  return (
    <>
      <h1>Invite a device</h1>
      <form className="invite" onSubmit={create}>
        <div className="name">
          <label htmlFor="name">Name of the device</label>
          <input
            id="name"
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              setError("");
            }}
            placeholder="kitchen-tablet"
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            required
            aria-describedby="hint"
          />
        </div>
        <div>
          <label htmlFor="hours">Works for</label>
          <select id="hours" value={hours} onChange={(e) => setHours(Number(e.target.value))}>
            <option value={1}>1 hour</option>
            <option value={24}>24 hours</option>
            <option value={168}>7 days</option>
          </select>
        </div>
        <button type="submit" className="primary">
          Create invite
        </button>
        <div id="hint" role="status" className={error ? "hint wrong" : "hint"}>
          {error || HINT}
        </div>
      </form>
      {joined && (
        <div role="status" className="note">
          <strong>{joined.name} has joined.</strong>{" "}
          <a href={`#/devices/${joined.name}`}>Open its page</a>
        </div>
      )}
      {created && !joined && !cancelled && (
        <Created key={created.id} invite={created} now={hub.now} />
      )}
      <section aria-labelledby="open">
        <h2 id="open">Waiting to join</h2>
        {invites.length === 0 ? (
          <p className="empty">No open invites.</p>
        ) : (
          <div className="panel scroll">
            <table>
              <thead>
                <tr>
                  <th scope="col">Device</th>
                  <th scope="col" className="wide">
                    Address
                  </th>
                  <th scope="col">Time left</th>
                  <th scope="col">
                    <span className="hidden">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {invites.map((i) => (
                  <tr key={i.id}>
                    <td className="strong">{i.name}</td>
                    <td className="wide mono">{i.ip}</td>
                    <td>{span(Math.max(0, i.expires_at - hub.now))}</td>
                    <td className="end">
                      <button
                        type="button"
                        className="secondary"
                        aria-label={`Cancel the invite for ${i.name}`}
                        onClick={() => cancel(i)}
                      >
                        Cancel
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}
