export interface Overview {
  providers: number;
  accounts: number;
  accounts_healthy: number;
  accounts_expired: number;
  models: number;
  models_available: number;
  requests_24h: number;
  failures_24h: number;
  prompt_tokens_24h: number;
  completion_tokens_24h: number;
  avg_latency_ms: number;
  routing_policy: string;
  recent_errors: RequestLog[];
}

export interface Provider {
  id: string;
  slug: string;
  display_name: string;
  kind: string;
  base_url: string;
  enabled: boolean;
  builtin: boolean;
}

export interface Quota {
  kind: string;
  total: number | null;
  remaining: number | null;
  used: number | null;
  unit: string | null;
  source: string;
  available: boolean;
  captured_at: string;
}

export interface AccountRow {
  account: {
    id: string;
    label: string;
    status: string;
    enabled: boolean;
    priority: number;
    plan: string | null;
    expires_at: string | null;
    last_error: string | null;
  };
  provider_slug: string;
  provider_name: string;
  quota: Quota | null;
}

export interface Capabilities {
  streaming: boolean;
  tools: boolean;
  images: boolean;
  reasoning: boolean;
}

export interface Model {
  id: string;
  provider_slug: string;
  upstream_id: string;
  display_name: string;
  context_window: number | null;
  max_output_tokens: number | null;
  input_per_mtok: number | null;
  output_per_mtok: number | null;
  free_tier: boolean | null;
  capabilities: Capabilities;
  available: boolean;
}

export interface Chain {
  id: string;
  alias: string;
  steps: string[];
  is_default: boolean;
}

export interface ApiKeyRow {
  id: string;
  name: string;
  prefix: string;
  kind: string;
  enabled: boolean;
  expires_at: string | null;
  requests_per_minute: number | null;
  token_budget: number | null;
  tokens_used: number;
  created_at: string;
  last_used_at: string | null;
}

export interface RequestLog {
  id: string;
  requested_model: string;
  model_id: string | null;
  provider_id: string | null;
  status: number;
  error_code: string | null;
  duration_ms: number;
  prompt_tokens: number | null;
  completion_tokens: number | null;
  streamed: boolean;
  retries: number;
  routing_reason: string | null;
  created_at: string;
}

export interface UsagePoint {
  day: string;
  requests: number;
  failures: number;
  prompt_tokens: number;
  completion_tokens: number;
}

export interface Diagnostics {
  version: string;
  bind: string;
  database: string;
  routing_policy: string;
  mock_provider_enabled: boolean;
  private_upstreams_allowed: boolean;
  providers: Array<{
    slug: string;
    display_name: string;
    kind: string;
    base_url: string;
    enabled: boolean;
    builtin: boolean;
    registered: boolean;
  }>;
  accounts: number;
  models: number;
}
