// The chip face (issue #1575): the one class string both chip species
// wear everywhere they mount -- the composer row and the sent bubble's
// question paragraph alike. DESIGN.md's `chip` component entry is the
// canonical description; this constant is its single carrier (the third
// copy triggered the extraction). The bubble-side top-ups (chip spacing
// and vertical alignment) are the question paragraph's own variants,
// never part of the face.
import { bareButtonReset } from "../../lib/buttonReset";

export const CHIP_FACE =
  "inline-flex min-w-0 max-w-full items-center gap-1 rounded-md bg-chip-surface px-1.5 leading-5 text-[13px] font-medium text-secondary-foreground";

// The per-chip withdrawal button's one class string: bare-reset, the transit
// hover, and the page-ground focus ring (the chip sits on page grounds
// everywhere it mounts); the muted glyph keeps the button quiet until hover.
// Extracted at the third copy (the chip-face precedent).
export const CHIP_REMOVE_BUTTON = `${bareButtonReset} hover:bg-transit -m-0.5 shrink-0 rounded-sm p-0.5 text-muted-foreground outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring`;
