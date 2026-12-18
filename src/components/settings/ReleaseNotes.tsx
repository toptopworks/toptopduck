import { useIntl } from "react-intl";

import { parseReleaseNotes, releaseNotesLang } from "./release-notes";

/** The About update dialog's rendered release notes (issue #1577). The
 *  updater manifest's `notes` field (the release body) goes through the
 *  `release-notes` grammar parse -- locale segment pick, PR-tail strip,
 *  footer cut -- and draws as native settings-styled nodes: semibold section
 *  titles over compact bulleted item lines, or plain lines when the body is
 *  not in the canonical shape. No markdown library and no HTML surface: every
 *  node here is a React text node, so the manifest payload cannot inject
 *  markup. Renders nothing for an empty parse. */
export function ReleaseNotes({ notes }: { notes: string }) {
  const intl = useIntl();
  const parsed = parseReleaseNotes(notes, releaseNotesLang(intl.locale));
  if (parsed.kind === "sections") {
    return (
      <div className="grid gap-4">
        {parsed.sections.map((section, index) => (
          <section key={index} className="grid gap-1.5">
            <h3 className="text-foreground text-sm font-semibold leading-snug">
              {section.title}
            </h3>
            <ul className="text-foreground marker:text-muted-foreground list-disc space-y-1 pl-4 text-[13px] leading-relaxed">
              {/* Index keys: the list is a static derivation of one immutable
               * `notes` string -- it never reorders, and repeated item text
               * would collide a content key. */}
              {section.items.map((item, index) => (
                <li key={index}>{item}</li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    );
  }
  if (parsed.lines.length === 0) return null;
  return (
    <div className="grid gap-1">
      {parsed.lines.map((line, index) => (
        <p key={index} className="text-foreground text-[13px] leading-relaxed">
          {line}
        </p>
      ))}
    </div>
  );
}
