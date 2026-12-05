import { useCallback, useEffect, useRef } from "react";

// The tooltip trigger's pointer leg (issue #1438): a controlled tooltip must
// refuse open intents that are not a real pointer re-entry, because a closing
// overlay hands focus back to the trigger as programmatic focus and Radix's
// tooltip opens on any focus. Shared by the three triggers that pair a
// tooltip with an overlay: the artifact header's more-menu, the composer's
// provider picker, and the result face's export action.
//
// The native pointerleave listener is the measured backstop (issue #1438
// review): when the pointer leaves the trigger into a portal layer, the
// layer's pointer-events suppression can keep React from deriving the
// synthetic onPointerLeave -- the marker would strand "on" and wave a phantom
// open through. The native event is authoritative; a double run (synthetic +
// native) is idempotent.
//
// attachTrigger is a stable callback ref, not a mount effect: some triggers
// remount across state transitions and the listener must rebind to the new
// node, where a mount effect would stay attached to the detached one. Its
// stable identity keeps React from replaying the detach/attach pair every
// render.
export function useTooltipPointerLeg() {
  const pointerOnTriggerRef = useRef(false);
  const detachRef = useRef<(() => void) | null>(null);

  const attachTrigger = useCallback((element: HTMLElement | null) => {
    detachRef.current?.();
    detachRef.current = null;
    if (element === null) return;
    const onNativeLeave = () => {
      pointerOnTriggerRef.current = false;
    };
    element.addEventListener("pointerleave", onNativeLeave);
    detachRef.current = () => {
      element.removeEventListener("pointerleave", onNativeLeave);
    };
  }, []);

  useEffect(() => () => detachRef.current?.(), []);

  const onPointerEnter = useCallback(() => {
    pointerOnTriggerRef.current = true;
  }, []);

  // The marker and the reset escape as functions, never as the ref itself:
  // the React hooks lint forbids reading a ref during render, and a ref
  // handed back through an object reads as render-time access at the call
  // site. The gate only runs inside handlers (onOpenChange), where reading
  // is legal.
  const isPointerOnTrigger = useCallback(() => pointerOnTriggerRef.current, []);
  const clearPointer = useCallback(() => {
    pointerOnTriggerRef.current = false;
  }, []);

  // The leave side is NOT a member: the native pointerleave backstop bound by
  // attachTrigger already writes the same marker to the same value and is a
  // strict superset of the synthetic leave (the portal-suppression case it
  // exists for), so a consumer-facing onPointerLeave prop would be a browser
  // no-op.
  return { attachTrigger, onPointerEnter, isPointerOnTrigger, clearPointer };
}
