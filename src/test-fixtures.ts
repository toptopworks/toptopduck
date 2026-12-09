// Shared test fixtures for the IPC wire types (issue #967). Every hand-rolled
// full literal was migrated here: the next schema field lands as one factory
// edit for every typed call site instead of another sweep across the test
// tree (the tax already paid for content_hash #381, enabled_agents #932,
// enabled + disabled_skills #966). Per-test variants go through the
// `overrides` parameter (spread AFTER the baseline). The vi.mock-hoisted
// config literals (App.i18n / App.theme / App.sidebarWiring /
// App.coldStartGuide) cannot import this module and stay hand-rolled there.
import type { AppConfig } from "./types/app-config";
import type { BuiltinScanResult } from "./types/cli-tool";
import type { SkillEntry } from "./types/skills";

// The default SkillEntry: a minimal-but-real registry row (all required wire
// fields, only the name varying) as the composer / settings / shell tests
// mint it. `overrides` carries the per-test variants (acquired, link_target,
// content_hash, ...) so each test states only what it actually exercises.
export function skillEntry(name: string, overrides?: Partial<SkillEntry>): SkillEntry {
  return {
    id: name,
    name,
    description: `${name} skill`,
    acquired: "local",
    license: null,
    compatibility: null,
    body: "",
    link_target: null,
    content_hash: "ab".repeat(32),
    enabled: true,
    covers_builtin: false,
    plugin: null,
    ...overrides,
  };
}

// The default AppConfig: an empty-registry, built-in-runtime document with
// the engine/tunable values most tests treat as just-shape noise. Overrides
// (spread AFTER the baseline) carry the per-file deltas (format_version 1, a
// non-flat grouping, ...) and the fields a test actually exercises.
export function baseAppConfig(overrides?: Partial<AppConfig>): AppConfig {
  return {
    format_version: 2,
    memory_extraction_profile: null,
    theme: "system",
    locale: "system",
    engine: { memory_limit: "512MB", threads: 1, row_cap: 100, extension_channel: "off" },
    privacy: { send_samples: true },
    provider: {
      profiles: [
        {
          id: "default",
          display_name: "Anthropic",
          protocol: "anthropic",
          base_url: "https://api.anthropic.com",
          model: "claude-sonnet-4-6",
        },
      ],
      active_profile: "default",
    },
    export: { last_dir: null, default_format: "csv" },
    tunables: { window_turns: 6, result_count_cap: 12 },
    shell: { sidebar_collapsed: false },
    mcp_servers: { servers: [] },
    cli_tools: { tools: [] },
    sessions_dir: null,
    default_runtime: { kind: "built_in" },
    last_model_postures: {},
    enabled_agents: [],
    materialized_builtin_agents: [],
    disabled_skills: [],
    ...overrides,
  };
}

// The default BuiltinScanResult: the rescan IPC's quiet answer (the shared
// config baseline, no detections, no skill materialize failures). The
// widened wire type landed mid-chain (#1016) and paid a fifteen-site sweep
// the factory exists to absorb; later schema fields land here instead.
export function scanResult(overrides?: Partial<BuiltinScanResult>): BuiltinScanResult {
  return {
    config: baseAppConfig(),
    scan: [],
    skill_materialize_failures: [],
    ...overrides,
  };
}
