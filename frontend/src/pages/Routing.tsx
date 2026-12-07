import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorMessage } from "../api";
import type { Chain, Model, Overview } from "../types";

export default function RoutingPage() {
  const [chains, setChains] = useState<Chain[]>([]);
  const [models, setModels] = useState<Model[]>([]);
  const [policy, setPolicy] = useState("");
  const [alias, setAlias] = useState("");
  const [steps, setSteps] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  const load = useCallback(async () => {
    setError("");
    try {
      const [chainRows, modelRows, overview] = await Promise.all([
        api<Chain[]>("/chains"),
        api<Model[]>("/models"),
        api<Overview>("/overview"),
      ]);
      setChains(chainRows);
      setModels(modelRows);
      setPolicy(overview.routing_policy);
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
    setNotice("");
    const parsed = steps
      .split(",")
      .map((step) => step.trim())
      .filter((step) => step.length > 0);
    try {
      await api("/chains", {
        method: "POST",
        body: JSON.stringify({ alias, steps: parsed }),
      });
      setAlias("");
      setSteps("");
      setNotice("Chain saved. Clients can now send the alias as their model.");
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  async function remove(chain: Chain) {
    if (!window.confirm(`Delete chain “${chain.alias}”?`)) {
      return;
    }
    try {
      await api(`/chains/${encodeURIComponent(chain.alias)}`, { method: "DELETE" });
      await load();
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  const modelIds = models.filter((model) => model.available).map((model) => model.id);

  return (
    <div className="stack">
      {error && <p className="error-text">{error}</p>}
      {notice && <p className="notice">{notice}</p>}

      <section className="panel">
        <h2>Selection policy</h2>
        <p className="muted">
          Active policy: <code>{policy || "priority"}</code>. Set it with{" "}
          <code>PUZZLE_ROUTING_POLICY</code> (priority, round_robin, least_in_flight, quota_aware,
          latency_aware, affinity).
        </p>
        <p className="muted">
          Within a chain, step order always wins. The policy only orders accounts inside one step.
        </p>
      </section>

      <section className="panel">
        <h2>New chain</h2>
        <p className="muted">
          A client sends the alias as its model; the gateway tries each step in order and falls back
          only when a failure is safe to retry.
        </p>
        {modelIds.length > 0 && (
          <p className="muted small">Available model ids: {modelIds.join(", ")}</p>
        )}
        <form className="form-grid" onSubmit={create}>
          <label className="field">
            <span>Alias</span>
            <input value={alias} onChange={(event) => setAlias(event.target.value)} placeholder="coding-auto" />
          </label>
          <label className="field wide">
            <span>Steps (comma separated, highest priority first)</span>
            <input
              value={steps}
              onChange={(event) => setSteps(event.target.value)}
              placeholder="zai/glm-5.3, nvidia/meta/llama-3.1-70b-instruct"
            />
          </label>
          <button className="primary" type="submit" disabled={alias.trim() === "" || steps.trim() === ""}>
            Save chain
          </button>
        </form>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>Chains ({chains.length})</h2>
          <button className="ghost" type="button" onClick={() => void load()}>
            Refresh
          </button>
        </div>
        {chains.length === 0 ? (
          <p className="muted">No chains yet.</p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Alias</th>
                <th>Steps</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {chains.map((chain) => (
                <tr key={chain.id}>
                  <td><code>{chain.alias}</code></td>
                  <td>
                    <ol className="steps">
                      {chain.steps.map((step, index) => (
                        <li key={`${step}-${index}`}>{step}</li>
                      ))}
                    </ol>
                  </td>
                  <td>
                    <button className="ghost danger" type="button" onClick={() => void remove(chain)}>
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
