// The shared React rendering shell over the highlighter hook (ADR-0165): the
// fence CodeBlock and the trace summary fold both consume this one component
// so the span markup stays identical across surfaces. Colors ride the
// `--shiki-*` CSS variables; no innerHTML.

import { Fragment } from "react";
import { useHighlightedCode } from "./index";

/**
 * Renders `text` as highlighted spans once the highlighter chunk and the
 * `lang` grammar are ready; plain text while loading, for an unknown language,
 * or for a null language hint. Text content is always exactly `text`.
 */
export function HighlightedText({
  text,
  lang,
}: {
  text: string;
  lang: string | null;
}) {
  const lines = useHighlightedCode(text, lang);
  if (lines === undefined) return <>{text}</>;
  return (
    <>
      {lines.map((line, lineIndex) => (
        <Fragment key={lineIndex}>
          {lineIndex > 0 && "\n"}
          {line.map((span, spanIndex) => (
            <span key={spanIndex} style={span.style}>
              {span.text}
            </span>
          ))}
        </Fragment>
      ))}
    </>
  );
}
