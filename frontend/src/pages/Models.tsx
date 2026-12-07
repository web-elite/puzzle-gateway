import { useCallback, useEffect, useState } from "react";
import { api, errorMessage } from "../api";
import type { Model } from "../types";

interface RefreshResult {
  results: Array<{ provider: string; models?: number; error?: string }>;
}

export default function ModelsPage() {
  const [models, setModels] = useState<Model[]>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setError("");
    try {
      setModels(await api<Model[]>("/models"));
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function refresh() {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const result = await api<RefreshResult>("/models/refresh", { method: "POST" });
      const parts = result.results.map((entry) =>
        entry.error ? `${entry.provider}: ${entry.error}` : `${entry.provider}: ${entry.models} models`,
      );
      setNotice(parts.join(" · ") || "Nothing to refresh.");
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="stack">
      {error && <p className="error-text">{error}</p>}
      {notice && <p className="notice">{notice}</p>}

      <section className="panel">
        <div className="panel-head">
          <div>
            <h2>Catalogue ({models.length})</h2>
            <p className="muted">
              Capabilities come from the provider's own model metadata. A feature is only listed
              when the provider declares it.
            </p>
          </div>
          <button className="primary" type="button" onClick={() => void refresh()} disabled={busy}>
            {busy ? "Refreshing…" : "Refresh from providers"}
          </button>
        </div>

        {models.length === 0 ? (
          <p className="muted">
            No models yet. Add an account, then validate it — validation syncs the provider's
            catalogue.
          </p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Model</th>
                <th>Provider</th>
                <th>Context</th>
                <th>Capabilities</th>
                <th>Price / Mtok</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              {models.map((model) => (
                <tr key={model.id}>
                  <td>
                    <code>{model.id}</code>
                    <div className="muted small">{model.display_name}</div>
                  </td>
                  <td>{model.provider_slug}</td>
                  <td>{model.context_window ? model.context_window.toLocaleString() : "—"}</td>
                  <td className="chips">
                    {capabilityChips(model)}
                  </td>
                  <td>
                    {model.input_per_mtok === null && model.output_per_mtok === null
                      ? "—"
                      : `${model.input_per_mtok ?? "?"} / ${model.output_per_mtok ?? "?"}`}
                  </td>
                  <td>
                    <span className={model.available ? "badge ok" : "badge"}>{model.available ? "available" : "unavailable"}</span>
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

function capabilityChips(model: Model) {
  const chips: string[] = [];
  if (model.capabilities.streaming) chips.push("streaming");
  if (model.capabilities.tools) chips.push("tools");
  if (model.capabilities.images) chips.push("images");
  if (model.capabilities.reasoning) chips.push("reasoning");
  if (chips.length === 0) {
    return <span className="muted">none declared</span>;
  }
  return chips.map((chip) => (
    <span className="badge" key={chip}>
      {chip}
    </span>
  ));
}
