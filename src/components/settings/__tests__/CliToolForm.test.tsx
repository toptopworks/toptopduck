import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import * as dialogPlugin from "@tauri-apps/plugin-dialog";

import { CliToolForm } from "../CliToolForm";
import { upsertCliTool } from "../../../api";
import { log } from "../../../lib/log";
import { blankCliTool } from "../../../types/cli-tool";
import type { CliToolConfig } from "../../../types/cli-tool";
import { renderSettings } from "./helpers";

// The CLI tool form's executable path picker and derived-name contract
// (issue #1851). The dialog plugin and IPC are mocked; everything else runs
// against the real English catalog.
vi.mock("../../../api", () => ({
  upsertCliTool: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../../../lib/log", () => ({
  log: {
    trace: vi.fn(),
    debug: vi.fn(),
    info: vi.fn(),
    warn: vi.fn(),
    error: vi.fn(),
  },
}));

function makeTool(overrides: Partial<CliToolConfig> = {}): CliToolConfig {
  return {
    ...blankCliTool(),
    name: "pandoc",
    executable: "pandoc",
    ...overrides,
  };
}

function renderForm(
  tool: CliToolConfig,
  isEdit = false,
  existingNames: readonly string[] = [],
) {
  return renderSettings(
    <CliToolForm
      initialTool={tool}
      isEdit={isEdit}
      existingNames={existingNames}
      onSaved={vi.fn()}
      onCancel={vi.fn()}
    />,
  );
}

const nameField = () =>
  screen.getByLabelText(/Name \(locked after save\)/);
const executableField = () => screen.getByLabelText(/Executable/);
const browseButton = () =>
  screen.getByRole("button", { name: "Choose executable file" });

beforeEach(() => {
  vi.clearAllMocks();
});

describe("CliToolForm executable picker (issue #1851)", () => {
  it("fills the picked absolute path verbatim and derives a name when blank", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue(
      "C:\\Program Files\\My Tool\\My Cool Tool.EXE",
    );
    renderForm(blankCliTool());

    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(executableField()).toHaveValue(
        "C:\\Program Files\\My Tool\\My Cool Tool.EXE",
      );
    });
    expect(nameField()).toHaveValue("my-cool-tool");
    // No extension filter: Unix executables often carry no suffix.
    expect(dialogPlugin.open).toHaveBeenCalledWith({
      title: "Choose the executable file",
    });
  });

  it("never overwrites an existing name", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("/usr/bin/ffmpeg");
    renderForm(makeTool());

    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(executableField()).toHaveValue("/usr/bin/ffmpeg");
    });
    expect(nameField()).toHaveValue("pandoc");
  });

  it("treats a whitespace-only name as blank", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("C:\\Tools\\ffmpeg.exe");
    renderForm({ ...blankCliTool(), name: "   " });

    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(nameField()).toHaveValue("ffmpeg");
    });
  });

  it("leaves the name blank when the picked basename has no usable characters", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("C:\\Tools\\+++.exe");
    renderForm(blankCliTool());

    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(executableField()).toHaveValue("C:\\Tools\\+++.exe");
    });
    expect(nameField()).toHaveValue("");
  });

  it("does not derive a name from hand-typed executables", () => {
    renderForm(blankCliTool());

    fireEvent.change(executableField(), {
      target: { value: "C:\\Tools\\ffmpeg.exe" },
    });

    expect(nameField()).toHaveValue("");
  });

  it("leaves the form unchanged when the dialog is cancelled", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue(null);
    renderForm(makeTool());

    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(dialogPlugin.open).toHaveBeenCalledTimes(1);
    });
    expect(executableField()).toHaveValue("pandoc");
    expect(nameField()).toHaveValue("pandoc");
  });

  it("surfaces a dialog failure on the form error line and logs it", async () => {
    vi.mocked(dialogPlugin.open).mockRejectedValue(new Error("dialog down"));
    renderForm(blankCliTool());

    fireEvent.click(browseButton());

    expect(await screen.findByText("dialog down")).toBeInTheDocument();
    expect(log.warn).toHaveBeenCalledWith(
      "CliToolForm",
      "executable browse failed",
      expect.any(Error),
    );
  });

  it("clears a stale dialog failure from the error line once a later pick succeeds", async () => {
    vi.mocked(dialogPlugin.open)
      .mockRejectedValueOnce(new Error("dialog down"))
      .mockResolvedValue("/usr/bin/ffmpeg");
    renderForm(blankCliTool());

    fireEvent.click(browseButton());
    expect(await screen.findByText("dialog down")).toBeInTheDocument();

    fireEvent.click(browseButton());
    await waitFor(() => {
      expect(executableField()).toHaveValue("/usr/bin/ffmpeg");
    });
    expect(screen.queryByText("dialog down")).not.toBeInTheDocument();
  });

  it("keeps the picker usable in edit mode without touching the locked name", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("/usr/local/bin/pandoc-2");
    renderForm(makeTool(), true);

    expect(nameField()).toBeDisabled();
    fireEvent.click(browseButton());

    await waitFor(() => {
      expect(executableField()).toHaveValue("/usr/local/bin/pandoc-2");
    });
    expect(nameField()).toHaveValue("pandoc");
  });

  it("sends the derived name through save and shows the backend's conflict refusal", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("C:\\Tools\\pandoc.exe");
    // The real command rejects with the serde-tagged StoreCommandError
    // shape; the form renders the generic catalog line as the primary row and
    // the refusal detail in the technical-details fold (issue #1854).
    const detail = "name `pandoc` collides with a reserved tool name (built-in tool)";
    vi.mocked(upsertCliTool).mockRejectedValue({
      kind: "InvalidCliTool",
      data: detail,
    });
    const { container } = renderForm({
      ...blankCliTool(),
      description: "Convert documents",
    });

    fireEvent.click(browseButton());
    await waitFor(() => {
      expect(nameField()).toHaveValue("pandoc");
    });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(
      await screen.findByText("Invalid CLI tool registration"),
    ).toBeInTheDocument();
    const fold = container.querySelector("details.error-details");
    expect(fold?.textContent).toContain(detail);
    expect(upsertCliTool).toHaveBeenCalledWith(
      expect.objectContaining({
        name: "pandoc",
        executable: "C:\\Tools\\pandoc.exe",
      }),
    );
  });
});

describe("CliToolForm duplicate-name guard (issue #1853)", () => {
  const conflictCopy = /A CLI tool named "pandoc" already exists/;

  it("blocks a create-mode save whose name matches an existing registration", async () => {
    renderForm(
      makeTool({ name: "pandoc", description: "Convert documents" }),
      false,
      ["pandoc", "ffmpeg"],
    );

    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(await screen.findByText(conflictCopy)).toBeInTheDocument();
    expect(upsertCliTool).not.toHaveBeenCalled();
  });

  it("blocks a create-mode derived name that matches an existing registration", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("C:\\Tools\\pandoc.exe");
    renderForm(
      { ...blankCliTool(), description: "Convert documents" },
      false,
      ["pandoc"],
    );

    fireEvent.click(browseButton());
    await waitFor(() => {
      expect(nameField()).toHaveValue("pandoc");
    });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(await screen.findByText(conflictCopy)).toBeInTheDocument();
    expect(upsertCliTool).not.toHaveBeenCalled();
  });

  it("allows an edit-mode save under the same name", async () => {
    vi.mocked(upsertCliTool).mockResolvedValue({} as never);
    renderForm(makeTool({ description: "Convert documents" }), true, [
      "pandoc",
      "ffmpeg",
    ]);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => {
      expect(upsertCliTool).toHaveBeenCalledWith(
        expect.objectContaining({ name: "pandoc" }),
      );
    });
    expect(screen.queryByText(conflictCopy)).not.toBeInTheDocument();
  });

  it("allows a create-mode save with a distinct name", async () => {
    vi.mocked(upsertCliTool).mockResolvedValue({} as never);
    renderForm(
      makeTool({ name: "my-pandoc", description: "Convert documents" }),
      false,
      ["pandoc"],
    );

    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    await waitFor(() => {
      expect(upsertCliTool).toHaveBeenCalledWith(
        expect.objectContaining({ name: "my-pandoc" }),
      );
    });
    expect(screen.queryByText(conflictCopy)).not.toBeInTheDocument();
  });

  it("still sends a reserved name to the backend and shows its refusal", async () => {
    const detail = "name `explore` collides with a reserved tool name";
    vi.mocked(upsertCliTool).mockRejectedValue({
      kind: "InvalidCliTool",
      data: detail,
    });
    const { container } = renderForm(
      makeTool({ name: "explore", description: "Convert documents" }),
      false,
      [],
    );

    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(
      await screen.findByText("Invalid CLI tool registration"),
    ).toBeInTheDocument();
    const fold = container.querySelector<HTMLDetailsElement>(
      "details.error-details",
    );
    expect(fold).not.toBeNull();
    expect(fold?.open).toBe(false);
    expect(fold?.textContent).toContain(detail);

    fireEvent.click(screen.getByText("Technical details"));
    expect(fold?.open).toBe(true);
    expect(upsertCliTool).toHaveBeenCalledWith(
      expect.objectContaining({ name: "explore" }),
    );
  });
});

describe("CliToolForm error detail fold (issue #1854)", () => {
  it("keeps a detail-less dialog failure single-line without a fold", async () => {
    vi.mocked(dialogPlugin.open).mockRejectedValue(new Error("dialog down"));
    const { container } = renderForm(blankCliTool());

    fireEvent.click(browseButton());

    expect(await screen.findByText("dialog down")).toBeInTheDocument();
    expect(container.querySelector("details.error-details")).toBeNull();
    expect(
      screen.queryByText("Technical details"),
    ).not.toBeInTheDocument();
  });

  it("keeps a client-side preflight error single-line without a fold", async () => {
    const { container } = renderForm(blankCliTool());

    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(
      await screen.findByText(/The name can only use lowercase letters/),
    ).toBeInTheDocument();
    expect(container.querySelector("details.error-details")).toBeNull();
  });
});
