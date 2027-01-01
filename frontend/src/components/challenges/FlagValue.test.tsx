// src/components/challenges/FlagValue.test.tsx
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { describe, expect, it, vi } from "vitest";

import { FlagValue } from "@/components/challenges/FlagValue";
import i18n from "@/lib/i18n";

const HIDDEN = "PWN{a\u202eb\u200b} ";
const shown = () => document.querySelector("code")!;

function show(value: string) {
  const user = userEvent.setup();
  const onHide = vi.fn();
  const view = render(<FlagValue value={value} onHide={onHide} />);
  return { user, onHide, ...view };
}

describe("FlagValue", () => {
  it("keeps the direction to itself, and wraps a long flag", () => {
    show("PWN{x}");
    expect(shown()).toHaveAttribute("dir", "ltr");
    expect(shown()).toHaveClass("[unicode-bidi:isolate]", "wrap-anywhere", "whitespace-pre-wrap");
    expect(screen.queryByRole("note")).toBeNull();
  });

  it("names the characters that do not show, without adding anything to the text", () => {
    show(HIDDEN);
    expect(shown().textContent).toBe(HIDDEN);
    const marks = [...shown().querySelectorAll<HTMLElement>("[data-code]")];
    expect(marks.map((mark) => mark.dataset.code)).toEqual(["U+202E", "U+200B"]);
    for (const mark of marks) expect(mark).toHaveClass("inline-block", "before:content-[attr(data-code)]");
    expect(screen.getByRole("note")).toHaveTextContent("2 characters");
  });

  it("stays on a click: only the button hides it", async () => {
    const { user, onHide } = show("PWN{x}");
    await user.click(shown());
    await user.dblClick(shown());
    expect(onHide).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Hide" }));
    expect(onHide).toHaveBeenCalledOnce();
  });

  it("copies the exact value, and says so for that value only", async () => {
    const { user, rerender, onHide } = show(HIDDEN);
    await user.click(screen.getByRole("button", { name: "Copy" }));
    expect(await navigator.clipboard.readText()).toBe(HIDDEN);
    await screen.findByRole("button", { name: "Copied" });
    rerender(<FlagValue value="PWN{other}" onHide={onHide} />);
    expect(screen.getByRole("button", { name: "Copy" })).toBeInTheDocument();
  });

  it("says so when the browser refuses, without the flag in the message", async () => {
    const { user } = show("PWN{x}");
    const error = vi.spyOn(toast, "error");
    vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new Error("denied"));
    await user.click(screen.getByRole("button", { name: "Copy" }));
    expect(error.mock.calls).toEqual([[i18n.t("challenges:flag.copyFailed")]]);
    expect(screen.getByRole("button", { name: "Copy" })).toBeInTheDocument();
  });
});
