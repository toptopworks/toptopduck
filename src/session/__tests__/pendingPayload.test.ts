import { describe, expect, it, vi } from "vitest";
import {
  consumePendingPayload,
  runCommitChain,
  type PendingPayloadDeps,
} from "../pendingPayload";

function baseDeps(overrides: Partial<PendingPayloadDeps> = {}): PendingPayloadDeps {
  return {
    paths: ["/tmp/a.csv"],
    directories: [],
    question: "chart it",
    invocations: ["charting"],
    consumedRef: { current: null },
    onIngestConsumed: vi.fn(),
    onQuestionConsumed: vi.fn(),
    ingestDirectories: vi.fn().mockResolvedValue(true),
    ingestMany: vi.fn().mockResolvedValue(true),
    armWindow: vi.fn((verdict: () => Promise<boolean>) => void verdict()),
    hold: vi.fn(),
    onSeedData: vi.fn(),
    ask: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  };
}

describe("consumePendingPayload", () => {
  it("consumes a payload once: the same key never re-fires the clears or the hold", async () => {
    const deps = baseDeps();
    await consumePendingPayload(deps);
    await consumePendingPayload(deps);
    expect(deps.onIngestConsumed).toHaveBeenCalledTimes(1);
    expect(deps.onQuestionConsumed).toHaveBeenCalledTimes(1);
    expect(deps.ingestMany).toHaveBeenCalledTimes(1);
    expect(deps.hold).toHaveBeenCalledTimes(1);
    // The chain never asks directly: the queue slot's settle owns the exit.
    expect(deps.ask).not.toHaveBeenCalled();
  });

  it("includes the directories in the dedup key (ADR-0157)", async () => {
    const deps = baseDeps({ directories: ["/tmp/ds"] });
    await consumePendingPayload(deps);
    // A different directory tuple is a different key: the clear + chain
    // re-fire. The identical tuple is absorbed.
    const second = baseDeps({
      directories: ["/tmp/ds"],
      consumedRef: deps.consumedRef,
    });
    await consumePendingPayload(second);
    expect(deps.onIngestConsumed).toHaveBeenCalledTimes(1);
    expect(second.onIngestConsumed).not.toHaveBeenCalled();
    const third = baseDeps({
      directories: ["/tmp/other"],
      consumedRef: deps.consumedRef,
    });
    await consumePendingPayload(third);
    expect(third.onIngestConsumed).toHaveBeenCalledTimes(1);
  });

  it("hands the question to the queue slot; the slot owns the halt seed-back (#991 via #1500)", async () => {
    const deps = baseDeps({ ingestMany: vi.fn().mockResolvedValue(false) });
    await consumePendingPayload(deps);
    // The chain holds the question into the slot; the slot's settle(false)
    // exit does the seed-back through the #991 channels -- the chain
    // itself neither seeds nor asks.
    expect(deps.hold).toHaveBeenCalledWith("chart it", ["charting"]);
    expect(deps.ask).not.toHaveBeenCalled();
  });

  it("holds the question synchronously at arming, before the batch settles", async () => {
    let resolveIngest!: (loaded: boolean) => void;
    const deps = baseDeps({
      ingestMany: vi.fn(() => new Promise<boolean>((resolve) => { resolveIngest = resolve; })),
    });
    const done = consumePendingPayload(deps);
    // Files-first ordering: the slot is occupied at arming time, within the
    // same task, so a settle continuation can never race an empty slot.
    expect(deps.hold).toHaveBeenCalledTimes(1);
    expect(deps.ask).not.toHaveBeenCalled();
    resolveIngest(true);
    await done;
    expect(deps.ask).not.toHaveBeenCalled();
  });

  it("asks a bare question directly (no batch to hold behind)", async () => {
    const deps = baseDeps({ paths: [] });
    await consumePendingPayload(deps);
    expect(deps.ask).toHaveBeenCalledWith("chart it", ["charting"]);
    expect(deps.ingestMany).not.toHaveBeenCalled();
    expect(deps.hold).not.toHaveBeenCalled();
  });

  it("arms a data-only payload without holding a question", async () => {
    const deps = baseDeps({ question: null, invocations: [] });
    await consumePendingPayload(deps);
    expect(deps.ingestMany).toHaveBeenCalledTimes(1);
    expect(deps.hold).not.toHaveBeenCalled();
    expect(deps.ask).not.toHaveBeenCalled();
  });
});

describe("runCommitChain (ADR-0157)", () => {
  it("ingests directories BEFORE the file batch, sequentially", async () => {
    const order: string[] = [];
    const deps: Parameters<typeof runCommitChain>[0] = {
      directories: ["/tmp/ds1", "/tmp/ds2"],
      files: ["/tmp/a.csv"],
      question: null,
      invocations: [],
      ingestDirectories: vi.fn((path: string) => {
        order.push(`dir:${path}`);
        return Promise.resolve(true);
      }),
      ingestMany: vi.fn((paths: string[]) => {
        order.push(`files:${paths.join(",")}`);
        return Promise.resolve(true);
      }),
      armWindow: vi.fn((verdict: () => Promise<boolean>) => void verdict()),
      hold: vi.fn(),
      onSeedData: vi.fn(),
    };
    await new Promise<void>((done) => {
      deps.armWindow = (verdict) => void verdict().then(() => done());
      runCommitChain(deps);
    });
    expect(order).toEqual(["dir:/tmp/ds1", "dir:/tmp/ds2", "files:/tmp/a.csv"]);
    expect(deps.onSeedData).not.toHaveBeenCalled();
  });

  it("a directory failure stops the chain: files never start, the failed directory + the rest seed back", async () => {
    const deps: Parameters<typeof runCommitChain>[0] = {
      directories: ["/tmp/ok-ds", "/tmp/bad-ds"],
      files: ["/tmp/a.csv", "/tmp/b.csv"],
      question: "chart it",
      invocations: ["charting"],
      ingestDirectories: vi.fn((path: string) =>
        Promise.resolve(path !== "/tmp/bad-ds")),
      ingestMany: vi.fn().mockResolvedValue(true),
      armWindow: vi.fn((verdict: () => Promise<boolean>) => void verdict()),
      hold: vi.fn(),
      onSeedData: vi.fn(),
    };
    await new Promise<void>((done) => {
      deps.armWindow = (verdict) => void verdict().then(() => done());
      runCommitChain(deps);
    });
    // The succeeded directory stays consumed (it is a working-set asset
    // now); the failed one + the un-started files return.
    expect(deps.onSeedData).toHaveBeenCalledWith(["/tmp/bad-ds"], ["/tmp/a.csv", "/tmp/b.csv"]);
    expect(deps.ingestMany).not.toHaveBeenCalled();
    // The question still holds: the slot's settle(false) exit owns the
    // question + invocations seed-back through the #991 channels.
    expect(deps.hold).toHaveBeenCalledWith("chart it", ["charting"]);
  });

  it("holds the question synchronously at arming -- before the leg settles", () => {
    const deps = {
      directories: ["/tmp/ds"],
      files: [],
      question: "chart it",
      invocations: [],
      ingestDirectories: () => new Promise<boolean>(() => {}), // never settles
      ingestMany: vi.fn(),
      armWindow: vi.fn((verdict: () => Promise<boolean>) => void verdict()),
      hold: vi.fn(),
      onSeedData: vi.fn(),
    };
    // No await at all: the hold must land inside runCommitChain's own
    // synchronous task, before any settle continuation can run.
    runCommitChain(deps);
    expect(deps.hold).toHaveBeenCalledTimes(1);
    expect(deps.onSeedData).not.toHaveBeenCalled();
  });
});
