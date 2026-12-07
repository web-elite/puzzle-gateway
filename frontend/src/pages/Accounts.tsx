import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorMessage } from "../api";
import type { AccountRow, Provider, Quota } from "../types";

export default function AccountsPage() {
  const [accounts, setAccounts] = useState<AccountRow[]>([]);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [providerSlug, setProviderSlug] = useState("");
  const [label, setLabel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [priority, setPriority] = useState("100");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setError("");
    try {
      const [accountRows, providerRows] = await Promise.all([
        api<AccountRow[]>("/accounts"),
        api<Provider[]>("/providers"),
      ]);
      setAccounts(accountRows);
      setProviders(providerRows);
      setProviderSlug((current) => {
        if (current && providerRows.some((provider) => provider.slug === current)) {
          return current;
        }
        return providerRows[0]?.slug ?? "";
      });
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function create(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await api("/accounts", {
        method: "POST",
        body: JSON.stringify({
          provider_slug: providerSlug,
          label,
          api_key: apiKey,
          priority: Number(priority) || 100,
        }),
      });
      setLabel("");
      setApiKey("");
      setMessage("Account added. Run “Validate” to check the credential and sync models.");
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  async function validate(row: AccountRow) {
    setError("");
    setMessage("");
    try {
      const result = await api<{ ok: boolean; message: string | null }>(
        `/accounts/${row.account.id}/validate`,
        { method: "POST" },
      );
      setMessage(
        `${row.account.label}: ${result.ok ? "credential accepted" : "credential rejected"}${
          result.message ? ` — ${result.message}` : ""
        }`,
      );
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  async function toggle(row: AccountRow) {
    try {
      await api(`/accounts/${row.account.id}/enabled`, {
        method: "POST",
        body: JSON.stringify({ enabled: !row.account.enabled }),
      });
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  async function remove(row: AccountRow) {
    if (!window.confirm(`Delete account “${row.account.label}”? Its stored credential is removed.`)) {
      return;
    }
    try {
      await api(`/accounts/${row.account.id}`, { method: "DELETE" });
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  return (
    <div className="stack">
      {error && <p className="error-text">{error}</p>}
      {message && <p className="notice">{message}</p>}

      <section className="panel">
        <h2>Add account</h2>
        <p className="muted">
          The credential is encrypted with AES-256-GCM before it is stored and is never returned by
          the API.
        </p>
        <form className="form-grid" onSubmit={create}>
          <label className="field">
            <span>Provider</span>
            <select value={providerSlug} onChange={(event) => setProviderSlug(event.target.value)}>
              {providers.map((provider) => (
                <option key={provider.slug} value={provider.slug}>
                  {provider.display_name} ({provider.slug})
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>Label</span>
            <input value={label} onChange={(event) => setLabel(event.target.value)} placeholder="Personal key" />
          </label>
          <label className="field">
            <span>API key</span>
            <input
              type="password"
              value={apiKey}
              onChange={(event) => setApiKey(event.target.value)}
              placeholder="provider-issued secret"
              autoComplete="off"
            />
          </label>
          <label className="field">
            <span>Priority</span>
            <input value={priority} onChange={(event) => setPriority(event.target.value)} inputMode="numeric" />
          </label>
          <button
            className="primary"
            type="submit"
            disabled={busy || !providerSlug || label.trim() === "" || apiKey.trim() === ""}
          >
            {busy ? "Saving…" : "Add account"}
          </button>
        </form>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>Accounts ({accounts.length})</h2>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>
        {accounts.length === 0 ? (
          <p className="muted">No accounts yet.</p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Label</th>
                <th>Provider</th>
                <th>Status</th>
                <th>Quota</th>
                <th>Priority</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {accounts.map((row) => (
                <tr key={row.account.id}>
                  <td>
                    <strong>{row.account.label}</strong>
                    {row.account.last_error && <div className="muted small">{row.account.last_error}</div>}
                  </td>
                  <td>{row.provider_name}</td>
                  <td>
                    <span className={row.account.enabled ? "badge ok" : "badge"}>{row.account.status}</span>
                    {!row.account.enabled && <span className="badge warn">disabled</span>}
                  </td>
                  <td>{quotaLabel(row.quota)}</td>
                  <td>{row.account.priority}</td>
                  <td className="actions">
                    <button className="ghost" type="button" onClick={() => void validate(row)}>
                      Validate
                    </button>
                    <button className="ghost" type="button" onClick={() => void toggle(row)}>
                      {row.account.enabled ? "Disable" : "Enable"}
                    </button>
                    <button className="ghost danger" type="button" onClick={() => void remove(row)}>
                      Delete
                    </button>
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

// Quota is shown as reported. When the provider exposes no quota API the
// snapshot is unavailable, and the UI says so instead of inventing a number.
function quotaLabel(quota: Quota | null): string {
  if (!quota) {
    return "Not checked";
  }
  if (!quota.available) {
    return "Unavailable";
  }
  if (quota.remaining !== null && quota.total !== null && quota.total > 0) {
    return `${Math.round((quota.remaining / quota.total) * 100)}% left`;
  }
  if (quota.remaining !== null) {
    return `${quota.remaining} ${quota.unit ?? ""}`.trim();
  }
  return "Reported";
}
