import { Fragment, useCallback, useEffect, useState } from "react";
import { api, errorMessage } from "../api";
import type { RequestLog } from "../types";

export default function RequestsPage() {
  const [logs, setLogs] = useState<RequestLog[]>([]);
  const [error, setError] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);

  const load = useCallback(async () => {
    setError("");
    try {
      setLogs(await api<RequestLog[]>("/logs?limit=200"));
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <div className="stack">
      {error && <p className="error-text">{error}</p>}

      <section className="panel">
        <div className="panel-head">
          <div>
            <h2>Request log</h2>
            <p className="muted">
              Prompt and response bodies are not stored. Click a row to see why it was routed where it
              was.
            </p>
          </div>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>

        {logs.length === 0 ? (
          <p className="muted">No requests recorded yet.</p>
        ) : (
          <table className="clickable">
            <thead>
              <tr>
                <th>When</th>
                <th>Requested</th>
                <th>Served by</th>
                <th>Status</th>
                <th>Tokens</th>
                <th>Latency</th>
                <th>Retries</th>
              </tr>
            </thead>
            <tbody>
              {logs.map((entry) => (
                <Fragment key={entry.id}>
                  <tr onClick={() => setExpanded(expanded === entry.id ? null : entry.id)}>
                    <td>{new Date(entry.created_at).toLocaleString()}</td>
                    <td><code>{entry.requested_model}</code></td>
                    <td>{entry.model_id ?? "—"}</td>
                    <td>
                      <span className={entry.status < 400 ? "badge ok" : "badge danger"}>
                        {entry.status}
                      </span>
                      {entry.streamed && <span className="badge">stream</span>}
                    </td>
                    <td>
                      {(entry.prompt_tokens ?? 0).toLocaleString()} /{" "}
                      {(entry.completion_tokens ?? 0).toLocaleString()}
                    </td>
                    <td>{entry.duration_ms} ms</td>
                    <td>{entry.retries}</td>
                  </tr>
                  {expanded === entry.id && (
                    <tr className="detail-row">
                      <td colSpan={7}>
                        <p>
                          <strong>Routing reason:</strong>{" "}
                          {entry.routing_reason ?? "not recorded"}
                        </p>
                        {entry.error_code && (
                          <p className="error-text">Error code: {entry.error_code}</p>
                        )}
                      </td>
                    </tr>
                  )}
                </Fragment>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
