import { beforeEach, describe, expect, it, vi } from "vitest";

// The skills IPC wire keys (ADR-0161 Decision 5): the enable and delete
// payloads carry the runtime id under the `id` key. Every other suite mocks
// the api module wholesale, so nothing else observes the payload shape -- a
// key typo there would ship green units and break every toggle at runtime.
// This pin rides the real api.ts against a mocked core invoke.

vi.mock("@tauri-apps/api/core");

import { invoke } from "@tauri-apps/api/core";
import { deleteSkill, setSkillEnabled } from "../api";

describe("skills IPC payload keys", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
  });

  it("setSkillEnabled sends the runtime id under the id key", async () => {
    vi.mocked(invoke).mockResolvedValue({ disabled_skills: [] });
    await setSkillEnabled("pdf-tools", true);
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("set_skill_enabled", {
      id: "pdf-tools",
      enabled: true,
    });
  });

  it("deleteSkill sends the runtime id under the id key", async () => {
    vi.mocked(invoke).mockResolvedValue(undefined);
    await deleteSkill("pdf-tools");
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("delete_skill", {
      id: "pdf-tools",
    });
  });
});
