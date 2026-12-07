import { useCallback, useEffect, useState } from "react";
import { api, errorMessage } from "../api";
import type { Diagnostics } from "../types";

export default function DiagnosticsPage() {
  const [diagnostics, setDiagnostics] = useState<Diagnostics | null>(null);
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    setError("");
    try {
      setDiagnostics(await api<Diagnostics>("/diagnostics"));
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (error) {
    return <p className="error-text">{error}</p>;
  }
  if (!diagnostics) {
    return <p className="muted">Loading…</p>;
  }

  return (
    <div className="stack">
      <section className="panel">
        <div className="panel-head">
          <h2>Runtime</h2>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>
        <dl className="kv">
          <dt>Version</dt>
          <dd>{diagnostics.version}</dd>
          <dt>Listen address</dt>
          <dd><code>{diagnostics.bind}</code></dd>
          <dt>Database</dt>
          <dd><code>{diagnostics.database}</code></dd>
          <dt>Routing policy</dt>
          <dd><code>{diagnostics.routing_policy}</code></dd>
          <dt>Accounts / models</dt>
          <dd>
            {diagnostics.accounts} / {diagnostics.models}
          </dd>
        </dl>
      </section>

      <section className="panel">
        <h2>Security posture</h2>
        <dl className="kv">
          <dt>Private upstreams</dt>
          <dd>
            <span className={diagnostics.private_upstreams_allowed ? "badge warn" : "badge ok"}>
              {diagnostics.private_upstreams_allowed ? "allowed" : "blocked (SSRF guard)"}
            </span>
          </dd>
          <dt>Mock provider</dt>
          <dd>
            <span className={diagnostics.mock_provider_enabled ? "badge warn" : "badge ok"}>
              {diagnostics.mock_provider_enabled ? "enabled — testing only" : "disabled"}
            </span>
          </dd>
        </dl>
      </section>

      <section className="panel">
        <h2>Providers</h2>
        <table>
          <thead>
            <tr>
              <th>Slug</th>
              <th>Name</th>
              <th>Kind</th>
              <th>Base URL</th>
              <th>Registered</th>
            </tr>
          </thead>
          <tbody>
            {diagnostics.providers.map((provider) => (
              <tr key={provider.slug}>
                <td><code>{provider.slug}</code></td>
                <td>{provider.display_name}</td>
                <td>{provider.kind}</td>
                <td><code>{provider.base_url}</code></td>
                <td>
                  <span className={provider.registered ? "badge ok" : "badge danger"}>
                    {provider.registered ? "yes" : "no"}
                  </span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        <p className="muted small">
          A provider is registered when its adapter was built at startup. A misconfigured base URL is
          reported here rather than crashing the gateway.
        </p>
      </section>
    </div>
  );
}
