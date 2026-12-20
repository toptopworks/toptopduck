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
    description: "Convert documents",
    executable: "pandoc",
    argv_template: ["{input}"],
    params: [
      {
        name: "input",
        description: "source file",
        delivery: "argv" as const,
        varargs: false,
      },
    ],
    ...overrides,
  };
}

function renderForm(tool: CliToolConfig, isEdit = false) {
  const onSaved = vi.fn();
  const onCancel = vi.fn();
  renderSettings(
    <CliToolForm
      initialTool={tool}
      isEdit={isEdit}
      onSaved={onSaved}
      onCancel={onCancel}
    />,
  );
  return { onSaved, onCancel };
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
    vi.mocked(upsertCliTool).mockRejectedValue(
      new Error("duplicate tool name: pandoc"),
    );
    renderForm({ ...blankCliTool(), description: "Convert documents" });

    fireEvent.click(browseButton());
    await waitFor(() => {
      expect(nameField()).toHaveValue("pandoc");
    });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    expect(
      await screen.findByText("duplicate tool name: pandoc"),
    ).toBeInTheDocument();
    expect(upsertCliTool).toHaveBeenCalledWith(
      expect.objectContaining({
        name: "pandoc",
        executable: "C:\\Tools\\pandoc.exe",
      }),
    );
  });
});
