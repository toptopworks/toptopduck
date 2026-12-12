import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import { IntlProvider } from "react-intl";

import { SkillRow } from "../SkillRow";
import { TooltipProvider } from "../../ui/tooltip";
import { skillEntry } from "../../../test-fixtures";

// ADR-0161 Decision 5 (issue #1754): a plugin component row carries the
// plugin ref, and the settings row marks it with the `plugin` acquired
// label alone (#1785 retired the display-name badge; the qualified id
// names the runtime identity).
describe("SkillRow plugin badge", () => {
  it("marks a plugin-acquired skill with the acquired label alone", () => {
    render(
      <IntlProvider locale="en">
        <TooltipProvider>
          <SkillRow
            skill={skillEntry("data-tools:sql-coach", {
              acquired: "plugin",
              plugin: {
                id: "opaque",
                slug: "data-tools",
                display_name: "Data Tools",
                enabled: true,
              },
            })}
            onToggleEnabled={() => {}}
            onOpen={() => {}}
          />
        </TooltipProvider>
      </IntlProvider>,
    );
    // The acquired label is the sole plugin badge; the display name stays
    // off the row (the qualified id already carries the plugin slug).
    expect(screen.getByText("plugin")).toBeTruthy();
    expect(screen.queryByText("Data Tools")).toBeNull();
    expect(screen.getByText("data-tools:sql-coach")).toBeTruthy();
  });

  it("locks the component switch while the owning plugin is off", () => {
    // ADR-0161 Decision 13: the row's enabled is the AND of both layers, so
    // the component switch must not pretend a write can turn the skill on.
    render(
      <IntlProvider locale="en">
        <TooltipProvider>
          <SkillRow
            skill={skillEntry("data-tools:sql-coach", {
              acquired: "plugin",
              enabled: false,
              plugin: {
                id: "opaque",
                slug: "data-tools",
                display_name: "Data Tools",
                enabled: false,
              },
            })}
            onToggleEnabled={() => {}}
            onOpen={() => {}}
          />
        </TooltipProvider>
      </IntlProvider>,
    );
    expect(screen.getByText("Plugin disabled")).toBeTruthy();
    expect(
      screen.getByRole("switch", { name: /Enable skill/ }),
    ).toBeDisabled();
  });
});
