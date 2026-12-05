import { describe, expect, it } from "vitest";
import { sessionKeys } from "../queryKeys";

// ADR-0159 D6: the lineage key rides the workingSet prefix so every
// working-set mutation's prefix invalidation (delete / replace / discard /
// turn-end) refreshes the lineage view. Moving it out of the prefix would
// leave a stale view after a delete -- this pins the nesting.
describe("sessionKeys.lineage", () => {
  it("nests under the workingSet prefix", () => {
    const lineage = sessionKeys.lineage("s1", "result_1");
    const workingSet = sessionKeys.workingSet("s1");
    expect(lineage.slice(0, workingSet.length)).toEqual(workingSet);
  });
});
