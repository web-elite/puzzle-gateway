import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorMessage } from "../api";
import type { ApiKeyRow } from "../types";

export default function ApiKeysPage() {
  const [keys, setKeys] = useState<ApiKeyRow[]>([]);
  const [name, setName] = useState("");
  const [kind, setKind] = useState("client");
  const [rpm, setRpm] = useState("");
  const [budget, setBudget] = useState("");
  const [issued, setIssued] = useState<string | null>(null);
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    setError("");
    try {
      setKeys(await api<ApiKeyRow[]>("/api-keys"));
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function create(event: FormEvent) {
    event.preventDefault();
    setError("");
    setIssued(null);
    try {
      const result = await api<{ key: string; record: ApiKeyRow }>("/api-keys", {
        method: "POST",
        body: JSON.stringify({
          name,
          kind,
          requests_per_minute: rpm.trim() === "" ? null : Number(rpm),
          token_budget: budget.trim() === "" ? null : Number(budget),
        }),
      });
      setIssued(result.key);
      setName("");
      setRpm("");
      setBudget("");
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  async function revoke(row: ApiKeyRow) {
    if (!window.confirm(`Revoke “${row.name}”? Clients using it stop working immediately.`)) {
      return;
    }
    try {
      await api(`/api-keys/${row.id}`, { method: "DELETE" });
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  return (
    <div className="stack">
      {error && <p className="error-text">{error}</p>}

      {issued && (
        <div className="panel issued">
          <h2>New key — copy it now</h2>
          <p className="muted">
            Only a hash is stored, so this value cannot be shown again.
          </p>
          <div className="key-row">
            <code>{issued}</code>
            <button
              className="ghost"
              type="button"
              onClick={() => {
                void navigator.clipboard?.writeText(issued);
              }}
            >
              Copy
            </button>
          </div>
          <button className="ghost" type="button" onClick={() => setIssued(null)}>
            Dismiss
          </button>
        </div>
      )}

      <section className="panel">
        <h2>Create key</h2>
        <p className="muted">
          Client keys can only call <code>/v1/*</code>. Admin keys can only call{" "}
          <code>/admin/api/*</code>. Keeping them apart means a leaked client key cannot administer
          the gateway.
        </p>
        <form className="form-grid" onSubmit={create}>
          <label className="field">
            <span>Name</span>
            <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Laptop" />
          </label>
          <label className="field">
            <span>Kind</span>
            <select value={kind} onChange={(event) => setKind(event.target.value)}>
              <option value="client">client — AI clients</option>
              <option value="admin">admin — dashboard only</option>
            </select>
          </label>
          <label className="field">
            <span>Requests / minute (optional)</span>
            <input value={rpm} onChange={(event) => setRpm(event.target.value)} inputMode="numeric" />
          </label>
          <label className="field">
            <span>Token budget (optional)</span>
            <input value={budget} onChange={(event) => setBudget(event.target.value)} inputMode="numeric" />
          </label>
          <button className="primary" type="submit" disabled={name.trim() === ""}>
            Create key
          </button>
        </form>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>Keys ({keys.length})</h2>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>
        {keys.length === 0 ? (
          <p className="muted">No keys yet.</p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Prefix</th>
                <th>Kind</th>
                <th>Limits</th>
                <th>Used</th>
                <th>Last used</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {keys.map((row) => (
                <tr key={row.id}>
                  <td>
                    <strong>{row.name}</strong>
                    {!row.enabled && <span className="badge warn">revoked</span>}
                  </td>
                  <td><code>{row.prefix}…</code></td>
                  <td>
                    <span className={row.kind === "admin" ? "badge warn" : "badge"}>{row.kind}</span>
                  </td>
                  <td className="muted small">
                    {row.requests_per_minute ? `${row.requests_per_minute} rpm` : "no rate limit"}
                    {" · "}
                    {row.token_budget ? `${row.token_budget.toLocaleString()} tokens` : "no token budget"}
                  </td>
                  <td>{row.tokens_used.toLocaleString()}</td>
                  <td>{row.last_used_at ? new Date(row.last_used_at).toLocaleString() : "never"}</td>
                  <td>
                    {row.enabled && (
                      <button className="ghost danger" type="button" onClick={() => void revoke(row)}>
                        Revoke
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
