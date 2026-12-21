// Viewport activation for code-block highlighting (issue #1860): one shared
// IntersectionObserver watches every mounted code block until it first enters
// the viewport, then releases it for good. Off-screen blocks stay plain and
// never tokenize; an environment without IntersectionObserver activates
// immediately, matching the eager behavior.

import { useEffect, useState } from "react";
import type { RefObject } from "react";

const callbacks = new Map<Element, () => void>();
let observer: IntersectionObserver | undefined;

function stopObserving(target: Element): void {
  callbacks.delete(target);
  observer?.unobserve(target);
  if (callbacks.size === 0 && observer !== undefined) {
    observer.disconnect();
    observer = undefined;
  }
}

function sharedObserver(): IntersectionObserver | undefined {
  if (typeof IntersectionObserver === "undefined") return undefined;
  observer ??= new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      const activate = callbacks.get(entry.target);
      if (activate === undefined) continue;
      // One-way activation: once a block has entered the viewport it is
      // released, so leaving the viewport never reverts it to plain text.
      stopObserving(entry.target);
      activate();
    }
  });
  return observer;
}

/**
 * Whether an element observed through `ref` has entered the viewport at least
 * once. Returns false until first intersection while an
 * `IntersectionObserver` exists, and true immediately when the API is absent.
 * Once true it never flips back.
 */
export function useHighlightViewport(ref: RefObject<Element | null>): boolean {
  const [isActive, setIsActive] = useState(() => typeof IntersectionObserver === "undefined");
  useEffect(() => {
    if (isActive) return;
    const element = ref.current;
    const instance = sharedObserver();
    if (element === null || instance === undefined) {
      setIsActive(true);
      return;
    }
    callbacks.set(element, () => setIsActive(true));
    instance.observe(element);
    return () => {
      if (callbacks.has(element)) stopObserving(element);
    };
  }, [isActive, ref]);
  return isActive;
}
