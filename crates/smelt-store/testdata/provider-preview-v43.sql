-- Frozen schema from provider-switch preview bc0f5121 (user_version 43).

CREATE TABLE launch_entry (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  label TEXT NOT NULL,
  command TEXT NOT NULL,
  provider TEXT
);

CREATE TABLE project (
  root TEXT PRIMARY KEY,
  position INTEGER NOT NULL UNIQUE CHECK (position >= 0)
);

CREATE TABLE project_repository (
  project_root TEXT NOT NULL,
  name TEXT NOT NULL,
  root TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  managed_link TEXT,
  PRIMARY KEY (project_root, name),
  UNIQUE (project_root, root),
  UNIQUE (project_root, position)
) WITHOUT ROWID;

CREATE TABLE project_repository_catalog (
  project_root TEXT PRIMARY KEY
) WITHOUT ROWID;

CREATE TABLE workset (
  id TEXT PRIMARY KEY,
  project_root TEXT NOT NULL,
  task TEXT NOT NULL,
  branch TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  UNIQUE (project_root, task),
  UNIQUE (project_root, branch),
  UNIQUE (project_root, position)
);

CREATE TABLE workset_repository (
  workset_id TEXT NOT NULL REFERENCES workset(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  root TEXT NOT NULL,
  worktree TEXT NOT NULL,
  base_ref TEXT NOT NULL,
  branch_created INTEGER NOT NULL CHECK (branch_created IN (0, 1)),
  position INTEGER NOT NULL CHECK (position >= 0),
  PRIMARY KEY (workset_id, name),
  UNIQUE (workset_id, position)
) WITHOUT ROWID;

CREATE TABLE session_group (
  id TEXT PRIMARY KEY,
  position INTEGER NOT NULL UNIQUE CHECK (position >= 0),
  custom_title TEXT,
  last_updated_at INTEGER NOT NULL DEFAULT 0,
  archived_at INTEGER,
  workset_id TEXT REFERENCES workset(id) ON DELETE SET NULL,
  closed_workset_root TEXT
);

CREATE TABLE session (
  id TEXT PRIMARY KEY,
  group_id TEXT NOT NULL REFERENCES session_group(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('terminal', 'acp')),
  cwd TEXT,
  custom_title TEXT,
  launch_label TEXT,
  launch_command TEXT,
  position INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0)
);
CREATE UNIQUE INDEX session_group_position_idx ON session(group_id, position);

CREATE TABLE acp_detail (
  session_id TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
  agent TEXT NOT NULL,
  profile_id TEXT,
  history_session_id TEXT,
  launch_command TEXT NOT NULL,
  pending_prompt TEXT,
  agent_definition_id TEXT,
  automation_id TEXT,
  pending_agent_preset TEXT,
  session_title TEXT
);
CREATE TABLE acp_launch_env (
  session_id TEXT NOT NULL REFERENCES acp_detail(session_id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (session_id, name)
) WITHOUT ROWID;
CREATE TABLE acp_config_value (
  session_id TEXT NOT NULL REFERENCES acp_detail(session_id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK (position >= 0),
  config_id TEXT NOT NULL,
  value_id TEXT NOT NULL,
  PRIMARY KEY (session_id, position)
) WITHOUT ROWID;

CREATE TABLE history_title (
  agent TEXT NOT NULL,
  profile_id TEXT NOT NULL DEFAULT '',
  resume_id TEXT NOT NULL,
  custom_title TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY (agent, profile_id, resume_id)
) WITHOUT ROWID;

CREATE TABLE automation (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  workspace_dir TEXT,
  position INTEGER NOT NULL CHECK (position >= 0),
  trigger_json BLOB NOT NULL,
  action_json BLOB NOT NULL,
  sinks_json BLOB NOT NULL
);
CREATE TABLE automation_state (
  automation_id TEXT PRIMARY KEY REFERENCES automation(id) ON DELETE CASCADE,
  next_run_at INTEGER,
  last_run_id TEXT
);
CREATE TABLE automation_run (
  id TEXT PRIMARY KEY,
  automation_id TEXT NOT NULL REFERENCES automation(id) ON DELETE CASCADE,
  source TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  scheduled_for INTEGER,
  started_at INTEGER,
  delivery_attempt_at INTEGER,
  delivery_attempts INTEGER NOT NULL DEFAULT 0 CHECK (delivery_attempts >= 0),
  finished_at INTEGER,
  session_id TEXT,
  provider_session_id TEXT,
  output TEXT,
  error TEXT,
  runtime_released_at INTEGER,
  context_json BLOB NOT NULL,
  error_code TEXT
);
CREATE INDEX automation_run_automation_created_idx
  ON automation_run(automation_id, created_at);
CREATE TABLE automation_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE automation_run_transcript (
  run_id TEXT PRIMARY KEY REFERENCES automation_run(id) ON DELETE CASCADE,
  entries_json BLOB NOT NULL,
  updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE agent_host_pref (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  hooks_enabled INTEGER NOT NULL CHECK (hooks_enabled IN (0, 1))
);
CREATE TABLE agent_acp_env (
  engine_kind_id TEXT NOT NULL,
  name TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (engine_kind_id, name)
) WITHOUT ROWID;
CREATE TABLE agent_acp_config_memory (
  engine_kind_id TEXT NOT NULL,
  config_id TEXT NOT NULL,
  value_id TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  PRIMARY KEY (engine_kind_id, config_id)
) WITHOUT ROWID;
CREATE TABLE agent_definition (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  description TEXT NOT NULL,
  engine_kind_id TEXT NOT NULL,
  prompt TEXT NOT NULL,
  plugins_json BLOB NOT NULL,
  mcp_servers_json BLOB NOT NULL DEFAULT X'5B5D',
  context_folders_json BLOB NOT NULL,
  context_links_json BLOB NOT NULL,
  model_provider TEXT NOT NULL DEFAULT '',
  model_id TEXT NOT NULL DEFAULT '',
  memory_enabled INTEGER NOT NULL DEFAULT 1 CHECK (memory_enabled IN (0, 1)),
  position INTEGER NOT NULL CHECK (position >= 0)
);
CREATE TABLE agent_memory_provenance (
  scope TEXT NOT NULL,
  file_name TEXT NOT NULL,
  trust TEXT NOT NULL CHECK (trust IN ('trusted', 'pending')),
  reason TEXT NOT NULL,
  session_id TEXT NOT NULL,
  written_at_ms INTEGER NOT NULL,
  PRIMARY KEY (scope, file_name)
) WITHOUT ROWID;
CREATE TABLE agent_memory_usage (
  scope TEXT NOT NULL,
  file_name TEXT NOT NULL,
  read_count INTEGER NOT NULL CHECK (read_count >= 0),
  last_read_at_ms INTEGER NOT NULL,
  PRIMARY KEY (scope, file_name)
) WITHOUT ROWID;
CREATE TABLE agent_profile (
  id TEXT PRIMARY KEY,
  kind_id TEXT NOT NULL,
  label TEXT NOT NULL,
  command TEXT NOT NULL,
  workspace_dir TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0)
);
CREATE TABLE agent_profile_env (
  profile_id TEXT NOT NULL REFERENCES agent_profile(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (profile_id, name)
) WITHOUT ROWID;
CREATE TABLE published_session (
  id TEXT PRIMARY KEY,
  cwd TEXT,
  launch TEXT,
  provider TEXT,
  conversation_id TEXT,
  title TEXT,
  phase TEXT NOT NULL,
  phase_since INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  structured_events INTEGER NOT NULL CHECK (structured_events IN (0, 1)),
  turn_events INTEGER NOT NULL CHECK (turn_events IN (0, 1)),
  agent_event_version INTEGER,
  tokens_used INTEGER,
  branch TEXT,
  dirty_files_json BLOB NOT NULL,
  cli_exited INTEGER NOT NULL DEFAULT 0 CHECK (cli_exited IN (0, 1))
);
CREATE TABLE paired_device (
  endpoint_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  paired_at_ms INTEGER NOT NULL,
  last_seen_at_ms INTEGER
) WITHOUT ROWID;
CREATE TABLE peer_node (
  runtime_id TEXT PRIMARY KEY,
  endpoint_id TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  relay_url TEXT,
  os TEXT,
  agent_access INTEGER NOT NULL DEFAULT 0 CHECK (agent_access IN (0, 1)),
  inbound INTEGER NOT NULL DEFAULT 0 CHECK (inbound IN (0, 1)),
  added_at_ms INTEGER NOT NULL
);
CREATE TABLE push_registration (
  device_endpoint_id TEXT PRIMARY KEY REFERENCES paired_device(endpoint_id) ON DELETE CASCADE,
  handle TEXT NOT NULL,
  relay_url TEXT NOT NULL,
  notify_approval INTEGER NOT NULL CHECK (notify_approval IN (0, 1)),
  notify_input INTEGER NOT NULL CHECK (notify_input IN (0, 1)),
  notify_failure INTEGER NOT NULL CHECK (notify_failure IN (0, 1)),
  updated_at_ms INTEGER NOT NULL,
  notify_success INTEGER NOT NULL DEFAULT 0 CHECK (notify_success IN (0, 1)),
  payload_version INTEGER NOT NULL DEFAULT 1 CHECK (payload_version >= 1),
  notify_message INTEGER NOT NULL DEFAULT 1 CHECK (notify_message IN (0, 1)),
  locale TEXT
) WITHOUT ROWID;
CREATE TABLE runtime_identity (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  runtime_id TEXT NOT NULL
);
CREATE TABLE workspace_catalog (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  epoch TEXT NOT NULL DEFAULT ''
);
CREATE TABLE launch_settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL CHECK (version >= 0)
);
CREATE TABLE history_agent_binding (
  agent TEXT NOT NULL,
  profile_id TEXT NOT NULL DEFAULT '',
  resume_id TEXT NOT NULL,
  agent_definition_id TEXT NOT NULL,
  PRIMARY KEY (agent, profile_id, resume_id)
) WITHOUT ROWID;
CREATE TABLE default_conversation_agent (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  agent_definition_id TEXT NOT NULL
);
CREATE TABLE new_session_pin (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  action_key TEXT NOT NULL UNIQUE
);
CREATE TABLE memory_settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  embedding_base_url TEXT NOT NULL,
  embedding_model TEXT NOT NULL,
  embedding_api_key TEXT NOT NULL,
  rerank_model_provider TEXT NOT NULL,
  rerank_model_id TEXT NOT NULL
);
CREATE TABLE remote_config (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  iroh_relay TEXT NOT NULL
);
CREATE TABLE terminal_theme (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL CHECK (version >= 0),
  dark INTEGER NOT NULL CHECK (dark IN (0, 1)),
  background INTEGER NOT NULL,
  foreground INTEGER NOT NULL,
  cursor INTEGER NOT NULL,
  selection INTEGER NOT NULL,
  search_hit INTEGER NOT NULL,
  search_hit_current INTEGER NOT NULL
);
CREATE TABLE terminal_theme_palette (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  color INTEGER NOT NULL
);
CREATE TABLE auto_model_provider (
  provider TEXT PRIMARY KEY
) WITHOUT ROWID;
CREATE TABLE quota_cache_status (
  provider_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('windows', 'copilot')),
  checked_at_ms INTEGER NOT NULL,
  error TEXT,
  copilot_unit TEXT CHECK (copilot_unit IN ('ai_credits', 'premium_requests')),
  copilot_remaining REAL,
  copilot_limit REAL,
  copilot_used REAL,
  CHECK (
    (kind = 'windows' AND copilot_unit IS NULL AND copilot_remaining IS NULL
      AND copilot_limit IS NULL AND copilot_used IS NULL)
    OR (kind = 'copilot' AND copilot_unit IS NOT NULL AND copilot_remaining IS NOT NULL)
  )
) WITHOUT ROWID;
CREATE TABLE quota_cache_window (
  provider_id TEXT NOT NULL REFERENCES quota_cache_status(provider_id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK (position >= 0),
  label TEXT NOT NULL,
  used_percent REAL NOT NULL,
  resets_at_ms INTEGER,
  reset_after_seconds INTEGER,
  scope TEXT,
  PRIMARY KEY (provider_id, position)
) WITHOUT ROWID;
CREATE TABLE quota_provider_pref (
  provider_id TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  keychain_denied INTEGER NOT NULL DEFAULT 0 CHECK (keychain_denied IN (0, 1))
) WITHOUT ROWID;
CREATE TABLE acp_provider_thread (
  session_id TEXT NOT NULL REFERENCES acp_detail(session_id) ON DELETE CASCADE,
  provider_key TEXT NOT NULL,
  agent TEXT NOT NULL,
  profile_id TEXT,
  agent_definition_id TEXT,
  history_session_id TEXT,
  covered_segment INTEGER NOT NULL CHECK (covered_segment >= 0),
  PRIMARY KEY (session_id, provider_key)
) WITHOUT ROWID;
CREATE TABLE acp_provider_segment (
  session_id TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  provider_key TEXT NOT NULL,
  history_session_id TEXT NOT NULL,
  first_turn INTEGER NOT NULL CHECK (first_turn >= 0),
  end_turn INTEGER NOT NULL CHECK (end_turn > first_turn),
  PRIMARY KEY (session_id, position),
  FOREIGN KEY (session_id, provider_key)
    REFERENCES acp_provider_thread(session_id, provider_key) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TABLE acp_context_handoff (
  session_id TEXT NOT NULL,
  delivery_id TEXT NOT NULL,
  provider_key TEXT NOT NULL,
  history_session_id TEXT,
  through_segment INTEGER NOT NULL CHECK (through_segment >= 0),
  status TEXT NOT NULL CHECK (status IN ('prepared', 'delivered', 'unknown')),
  PRIMARY KEY (session_id, delivery_id),
  FOREIGN KEY (session_id, provider_key)
    REFERENCES acp_provider_thread(session_id, provider_key) ON DELETE CASCADE
) WITHOUT ROWID;
