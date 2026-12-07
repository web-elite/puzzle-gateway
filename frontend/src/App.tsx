import { useState, type FormEvent } from "react";
import { api, clearAdminKey, errorMessage, setAdminKey } from "./api";
import type { Overview } from "./types";
import OverviewPage from "./pages/Overview";
import AccountsPage from "./pages/Accounts";
import ModelsPage from "./pages/Models";
import RoutingPage from "./pages/Routing";
import ApiKeysPage from "./pages/ApiKeys";
import RequestsPage from "./pages/Requests";
import DiagnosticsPage from "./pages/Diagnostics";

type PageId =
  | "overview"
  | "accounts"
  | "models"
  | "routing"
  | "keys"
  | "requests"
  | "diagnostics";

const PAGES: Array<{ id: PageId; label: string; title: string; blurb: string }> = [
  { id: "overview", label: "Overview", title: "Overview", blurb: "Health, traffic and recent failures" },
  { id: "accounts", label: "Accounts", title: "Accounts", blurb: "Provider credentials and quota" },
  { id: "models", label: "Models", title: "Models", blurb: "Discovered catalogue and capabilities" },
  { id: "routing", label: "Routing", title: "Routing", blurb: "Chains, policy and fallback order" },
  { id: "keys", label: "API Keys", title: "API Keys", blurb: "Client and admin keys" },
  { id: "requests", label: "Requests", title: "Requests", blurb: "Request log and routing reasons" },
  { id: "diagnostics", label: "Diagnostics", title: "Diagnostics", blurb: "Runtime configuration and provider wiring" },
];

export default function App() {
  const [connected, setConnected] = useState(false);
  const [page, setPage] = useState<PageId>("overview");

  if (!connected) {
    return (
      <>
        <Ambient />
        <Connect onConnected={() => setConnected(true)} />
      </>
    );
  }

  const active = PAGES.find((candidate) => candidate.id === page) ?? PAGES[0];

  return (
    <>
      <Ambient />
      <div className="shell">
        <aside className="sidebar">
          <div className="brand">
            <span className="brand-mark">◈</span>
            <div>
              <strong>Puzzle Gateway</strong>
              <span className="muted small">local control panel</span>
            </div>
          </div>
          <nav>
            {PAGES.map((item) => (
              <button
                key={item.id}
                className={item.id === page ? "nav-item active" : "nav-item"}
                onClick={() => setPage(item.id)}
                type="button"
              >
                {item.label}
              </button>
            ))}
          </nav>
          <div className="sidebar-foot">
            <button
              type="button"
              className="ghost full"
              onClick={() => {
                clearAdminKey();
                setConnected(false);
              }}
            >
              Lock panel
            </button>
            <p className="muted small">
              The admin key is held in memory only and is discarded on reload.
            </p>
          </div>
        </aside>

        <main className="main">
          <header className="topbar">
            <div>
              <h1>{active.title}</h1>
              <p className="muted">{active.blurb}</p>
            </div>
            <span className="topbar-chip">
              <span className="dot" />
              admin session · in memory
            </span>
          </header>
          <div className="content">
            {page === "overview" && <OverviewPage />}
            {page === "accounts" && <AccountsPage />}
            {page === "models" && <ModelsPage />}
            {page === "routing" && <RoutingPage />}
            {page === "keys" && <ApiKeysPage />}
            {page === "requests" && <RequestsPage />}
            {page === "diagnostics" && <DiagnosticsPage />}
          </div>
        </main>
      </div>
    </>
  );
}

function Ambient() {
  return (
    <div className="ambient" aria-hidden="true">
      <span className="ambient-orb orb-a" />
      <span className="ambient-orb orb-b" />
      <span className="ambient-orb orb-c" />
      <span className="ambient-grid" />
    </div>
  );
}

function Connect({ onConnected }: { onConnected: () => void }) {
  const [key, setKey] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError("");
    setAdminKey(key);
    try {
      await api<Overview>("/overview");
      onConnected();
    } catch (failure) {
      clearAdminKey();
      setError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="connect">
      <div className="connect-card">
        <span className="brand-mark large">◈</span>
        <h1>Puzzle Gateway</h1>
        <p className="muted">
          Enter an <strong>admin</strong> key to open the control panel. Client keys used by AI
          clients are intentionally refused here.
        </p>
        <form onSubmit={submit}>
          <label className="field">
            <span>Admin API key</span>
            <input
              type="password"
              value={key}
              onChange={(event) => setKey(event.target.value)}
              placeholder="pgk_local_admin_…"
              autoFocus
              autoComplete="off"
            />
          </label>
          {error && <p className="error-text">{error}</p>}
          <button className="primary full" type="submit" disabled={busy || key.trim().length === 0}>
            {busy ? "Checking…" : "Connect"}
          </button>
        </form>
        <p className="muted small">
          The key is kept in memory for this tab only. On first start the server prints a
          bootstrap admin key once, to stdout.
        </p>
      </div>
    </div>
  );
}
