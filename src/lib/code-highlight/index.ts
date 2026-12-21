// The lazy-highlighter loader and React binding (ADR-0165). The heavy
// implementation (shiki core, regex engine, boot grammars, alias table,
// singleton) lives in ./highlighter and is only reached through the dynamic
// import below, so the entry chunk carries none of its bytes. The facade
// carries the version counter that useSyncExternalStore subscribes to:
// it bumps when the highlighter chunk resolves and when a lazy grammar
// registers, driving the one-way plain -> highlighted switch.

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { log } from "../log";
import type { HighlightLines } from "./types";

export type { HighlightLine, HighlightLines, HighlightSpan } from "./types";

type HighlighterModule = typeof import("./highlighter");
type HighlightSession = import("./highlighter").HighlightSession;

// Per-component incremental sessions, keyed by an opaque object each hook
// instance creates once (WeakMap so the session dies with the component).
// Kept outside React state: tokenization is synchronous during render, so
// the session must advance in useMemo without re-rendering; the cache is
// pure and derivable from (code, lang), so a discarded concurrent render
// leaves nothing visible behind.
const sessions = new WeakMap<object, HighlightSession>();

let impl: HighlighterModule | undefined;
let loadPromise: Promise<HighlighterModule> | undefined;
let version = 0;
const listeners = new Set<() => void>();

function notify(): void {
  version += 1;
  for (const listener of listeners) listener();
}

function loadHighlighter(): Promise<HighlighterModule> {
  loadPromise ??= import("./highlighter").then(
    (mod) => {
      impl = mod;
      mod.subscribeGrammarLoaded(notify);
      mod.warmHighlighter();
      notify();
      return mod;
    },
    (error: unknown) => {
      loadPromise = undefined;
      throw error;
    },
  );
  return loadPromise;
}

function requestHighlighter(): void {
  void loadHighlighter().catch((error: unknown) => {
    log.warn("code-highlight", "highlighter chunk load failed", error);
  });
}

function subscribeHighlight(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function highlightVersion(): number {
  return version;
}

/** Schedule the highlighter chunk prefetch and singleton warmup for the first
 *  idle period (setTimeout fallback). Called once at app startup (main.tsx);
 *  a code block that appears earlier takes the same lazy path on demand. */
export function prefetchCodeHighlight(): void {
  if (typeof requestIdleCallback === "function") {
    requestIdleCallback(requestHighlighter);
  } else {
    setTimeout(requestHighlighter, 0);
  }
}

/**
 * Highlighted lines for a fence body, or `undefined` while the highlighter
 * chunk or a lazy grammar is still loading, when the language is unknown,
 * when the fence has no language, or while `isActive` is false (viewport
 * activation, issue #1860: off-screen blocks stay plain and never run the
 * tokenizer until the gate opens). The value moves from `undefined` to
 * highlighted at most once per (code, lang) and never back: once the module
 * and grammar are registered, later renders keep returning runs.
 *
 * Streaming updates ride a per-hook incremental session (issue #1860): an
 * appended delta reuses the committed prefix's spans and grammar state and
 * tokenizes only the changed tail, with results identical to a full
 * `highlightLines` call. Non-append rewrites and language switches reset the
 * session.
 */
export function useHighlightedCode(
  code: string,
  lang: string | null,
  isActive = true,
): HighlightLines | undefined {
  const version = useSyncExternalStore(subscribeHighlight, highlightVersion, highlightVersion);
  const [sessionKey] = useState<object>(() => ({}));
  useEffect(() => {
    if (isActive && lang !== null) requestHighlighter();
  }, [isActive, lang]);
  return useMemo(() => {
    // Version 0 means no load has completed; a non-zero version is the store's
    // invalidation key for the memoized result.
    if (!isActive || version === 0 || impl === undefined || lang === null) return undefined;
    const update = impl.updateHighlightSession(sessions.get(sessionKey) ?? null, code, lang);
    if (update === undefined) {
      sessions.delete(sessionKey);
      return undefined;
    }
    sessions.set(sessionKey, update.session);
    return update.lines;
  }, [isActive, code, lang, sessionKey, version]);
}
