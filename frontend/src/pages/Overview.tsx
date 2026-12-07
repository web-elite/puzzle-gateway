import { useCallback, useEffect, useState } from "react";
import { api, errorMessage } from "../api";
import type { Overview, UsagePoint } from "../types";

export default function OverviewPage() {
  const [overview, setOverview] = useState<Overview | null>(null);
  const [usage, setUsage] = useState<UsagePoint[]>([]);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [stats, series] = await Promise.all([
        api<Overview>("/overview"),
        api<UsagePoint[]>("/usage?days=14"),
      ]);
      setOverview(stats);
      setUsage(series);
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading && !overview) {
    return <p className="muted">Loading…</p>;
  }
  if (error) {
    return <p className="error-text">{error}</p>;
  }
  if (!overview) {
    return null;
  }

  const byDay = new Map<string, UsagePoint>();
  for (const point of usage) {
    const existing = byDay.get(point.day);
    if (existing) {
      existing.requests += point.requests;
      existing.failures += point.failures;
      existing.prompt_tokens += point.prompt_tokens;
      existing.completion_tokens += point.completion_tokens;
    } else {
      byDay.set(point.day, { ...point });
    }
  }
  const series = [...byDay.values()].sort((left, right) => left.day.localeCompare(right.day));
  const peak = Math.max(1, ...series.map((point) => point.requests));

  return (
    <div className="stack">
      <div className="cards">
        <Stat label="Requests (24h)" value={overview.requests_24h} note={`${overview.failures_24h} failed`} />
        <Stat label="Accounts" value={overview.accounts} note={`${overview.accounts_healthy} healthy`} />
        <Stat label="Models" value={overview.models_available} note={`${overview.models} discovered`} />
        <Stat
          label="Avg latency (24h)"
          value={overview.requests_24h > 0 ? `${Math.round(overview.avg_latency_ms)} ms` : "—"}
          note={`policy: ${overview.routing_policy}`}
        />
      </div>

      <section className="panel">
        <div className="panel-head">
          <h2>Traffic</h2>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>
        {series.length === 0 ? (
          <p className="muted">
            No requests recorded yet. Send a completion through <code>/v1/chat/completions</code>{" "}
            to populate this chart.
          </p>
        ) : (
          <div className="chart">
            {series.map((point) => (
              <div className="chart-column" key={point.day} title={`${point.day}: ${point.requests} requests, ${point.failures} failed`}>
                <div className="chart-bar-track">
                  <div
                    className="chart-bar"
                    style={{ height: `${Math.max(4, (point.requests / peak) * 100)}%` }}
                  />
                </div>
                <span className="muted small">{point.day.slice(5)}</span>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="panel">
        <h2>Recent failures</h2>
        {overview.recent_errors.length === 0 ? (
          <p className="muted">No failed requests in the last 24 hours.</p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>When</th>
                <th>Model</th>
                <th>Status</th>
                <th>Code</th>
                <th>Latency</th>
              </tr>
            </thead>
            <tbody>
              {overview.recent_errors.map((entry) => (
                <tr key={entry.id}>
                  <td>{new Date(entry.created_at).toLocaleString()}</td>
                  <td><code>{entry.requested_model}</code></td>
                  <td><span className="badge danger">{entry.status}</span></td>
                  <td>{entry.error_code ?? "—"}</td>
                  <td>{entry.duration_ms} ms</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>

      <section className="panel">
        <h2>Tokens (24h)</h2>
        <p className="muted">
          {overview.prompt_tokens_24h.toLocaleString()} prompt ·{" "}
          {overview.completion_tokens_24h.toLocaleString()} completion
        </p>
      </section>
    </div>
  );
}

function Stat({ label, value, note }: { label: string; value: string | number; note?: string }) {
  return (
    <div className="card">
      <span className="muted small">{label}</span>
      <strong className="stat-value">{value}</strong>
      {note && <span className="muted small">{note}</span>}
    </div>
  );
}
