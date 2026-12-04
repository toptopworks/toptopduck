import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useArtifactAutoOpen } from "../useArtifactAutoOpen";
import { artifactTurn, materialized, textual } from "./fixtures";
import type { ThreadEntry, TurnRecord } from "../../types/thread";

// Tests for the artifact auto-open one-shot (ADR-0124 Decision 3, issue
// #1088): a delivered manifest opens the manifest's primary file tab ONCE
// per candidate -- the signature key absorbs rerenders and late duplicate
// arrivals, while a fresh delivery re-arms. The hook is plain React refs
// over a thread argument, so renderHook drives it directly (the
// useRightSidebarCollapse pattern).

function harness(initial: ThreadEntry[]) {
  const deliverFile = vi.fn();
  const { result, rerender } = renderHook(
    ({ thread }) => useArtifactAutoOpen(thread, deliverFile),
    { initialProps: { thread: initial } },
  );
  return { deliverFile, result, rerender };
}

describe("useArtifactAutoOpen", () => {
  it("a live artifact-only delivery opens the primary's instance tab", () => {
    // The live sequence: the optimistic append lands WITHOUT a manifest
    // (settle-computed fields are backend-only), then the turn-end refetch
    // replaces it with the recorded row. The init scan spends nothing on
    // the artifact-less first hop, so the manifest hop auto-opens.
    const h = harness([]);
    act(() => h.rerender({ thread: [textual("optimistic append")] }));
    expect(h.deliverFile).not.toHaveBeenCalled();
    act(() => h.rerender({ thread: [artifactTurn(["/a/page.html", "/a/report.pdf"])] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
    expect(h.deliverFile).toHaveBeenCalledWith("/a/page.html");
  });

  it("never re-fires for the same candidate: rerenders and duplicate arrivals", () => {
    const h = harness([]);
    const turn = artifactTurn(["/a/page.html"]);
    act(() => h.rerender({ thread: [textual("optimistic append")] }));
    act(() => h.rerender({ thread: [turn] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
    // A rerender with a fresh array identity (a refetch rebuilt the thread)
    // and a LATE DUPLICATE (the manifest seen again after a later
    // artifact-less turn) both carry the same signature -- no re-consume.
    act(() => h.rerender({ thread: [{ ...turn }] }));
    act(() => h.rerender({ thread: [turn, materialized("result_1")] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
  });

  it("a genuinely fresh delivery re-arms (different signature)", () => {
    const h = harness([]);
    act(() => h.rerender({ thread: [textual("optimistic append")] }));
    act(() => h.rerender({ thread: [artifactTurn(["/a/first.pdf"])] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
    act(() =>
      h.rerender({ thread: [artifactTurn(["/a/first.pdf"]), artifactTurn(["/a/second.pdf"])] }),
    );
    expect(h.deliverFile).toHaveBeenCalledTimes(2);
    expect(h.deliverFile).toHaveBeenLastCalledWith("/a/second.pdf");
  });

  it("a new turn re-delivering the SAME paths re-arms (the regenerated file)", () => {
    // Round 1 opens the report; round 2 overwrites the SAME file and
    // re-presents it. The signature pins the owning turn's thread position,
    // so the fresh delivery re-arms even though the paths are unchanged --
    // the tab strip moves onto the regenerated content instead of sitting
    // on the stale round-1 view.
    const h = harness([]);
    // The live sequence's first hop: the optimistic append carries no
    // manifest, so the init scan spends nothing and the manifest hop fires.
    act(() => h.rerender({ thread: [textual("optimistic append")] }));
    act(() => h.rerender({ thread: [artifactTurn(["/a/report.pdf"])] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
    act(() =>
      h.rerender({ thread: [artifactTurn(["/a/report.pdf"]), artifactTurn(["/a/report.pdf"])] }),
    );
    expect(h.deliverFile).toHaveBeenCalledTimes(2);
    expect(h.deliverFile).toHaveBeenLastCalledWith("/a/report.pdf");
  });

  it("a both-present turn puts the artifact on stage (the result tab stays on the strip)", () => {
    // ADR-0124 Decision 3 (#1724): the artifact is the explicit delivery, so
    // it takes the active pointer; the promotion's result tab was opened by
    // the settle path and stays clickable on the strip.
    const h = harness([]);
    // The live sequence: the optimistic append carries no manifest (the init
    // scan spends nothing), then the turn-end refetch brings the recorded row
    // with BOTH the Materialized outcome and the manifest.
    act(() => h.rerender({ thread: [textual("optimistic append")] }));
    const both = artifactTurn(["/a/x.pdf"], (materialized("result_1").data as TurnRecord).outcome);
    act(() => h.rerender({ thread: [both] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
    expect(h.deliverFile).toHaveBeenCalledWith("/a/x.pdf");
    // The verdict is per-delivery: a later rerender must not re-fire it.
    act(() => h.rerender({ thread: [{ ...both }] }));
    expect(h.deliverFile).toHaveBeenCalledTimes(1);
  });

  it("spends silently on resume: a thread that already carries a manifest", () => {
    // The #771 mirror -- a remount onto a session whose manifest already
    // landed has nothing to auto-open; the folded posture holds.
    const h = harness([artifactTurn(["/a/page.html"])]);
    expect(h.deliverFile).not.toHaveBeenCalled();
    // A FRESH delivery after the mount still opens (the spend covered only
    // the resumed candidate).
    act(() => h.rerender({ thread: [artifactTurn(["/a/page.html"]), artifactTurn(["/a/new.pdf"])] }));
    expect(h.deliverFile).toHaveBeenCalledWith("/a/new.pdf");
  });

  it("does nothing on a thread with no manifest", () => {
    const h = harness([]);
    act(() => h.rerender({ thread: [materialized("result_1")] }));
    expect(h.deliverFile).not.toHaveBeenCalled();
  });
});
