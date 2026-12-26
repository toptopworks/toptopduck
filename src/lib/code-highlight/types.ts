import type { CSSProperties } from "react";

/** One highlighted run on a code line: its text and the inline style shiki
 *  assigned it. Colors arrive through `--shiki-*` CSS custom properties, so the
 *  light/dark pair switches with the `.dark` class without a re-tokenize. */
export interface HighlightSpan {
  text: string;
  style: CSSProperties;
}

/** One source line as highlighted runs. */
export type HighlightLine = readonly HighlightSpan[];

/** Highlighted lines: one entry per source line (ADR-0165). */
export type HighlightLines = readonly HighlightLine[];
