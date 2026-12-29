import { useEffect, useState } from "react";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useConfirmDialog } from "@/components/cluster/ConfirmDialog";
import { CodexDialog } from "./CodexDialog";
import { setPhone } from "./codexTestHarness";

afterEach(() => setPhone(false));

/** A menu that closes as the tab bar's does: by its own listeners on
 *  `document`, for Escape and for a press outside itself. */
function Menu({ onMenuClose, children }: { onMenuClose: () => void; children: React.ReactNode }) {
  useEffect(() => {
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") onMenuClose(); };
    document.addEventListener("keydown", key);
    document.addEventListener("mousedown", onMenuClose);
    return () => {
      document.removeEventListener("keydown", key);
      document.removeEventListener("mousedown", onMenuClose);
    };
  }, [onMenuClose]);
  return <div onClick={onMenuClose}>{children}</div>;
}

function Opener({ children }: { children?: (close: () => void) => React.ReactNode }) {
  const [open, setOpen] = useState(false);
  const [gone, setGone] = useState(false);
  return (
    <>
      <button type="button" onClick={(event) => { event.stopPropagation(); setOpen(true); }}>Open</button>
      {open && (
        <CodexDialog title="Outer" onClose={() => setOpen(false)}>
          {!gone && <button type="button" onClick={() => setGone(true)}>Vanish</button>}
          {children?.(() => setOpen(false))}
        </CodexDialog>
      )}
    </>
  );
}

function openOuter() {
  const opener = screen.getByRole("button", { name: "Open" });
  opener.focus();
  fireEvent.click(opener);
  return opener;
}

describe("CodexDialog", () => {
  it("takes the focus and gives it back to what opened it", () => {
    render(<Opener />);
    const opener = openOuter();
    expect(document.activeElement).toBe(screen.getByRole("dialog", { name: "Outer" }));
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(opener);
  });

  it("leaves the focus to a field inside, and still gives it back to the opener", () => {
    render(<Opener>{() => <input autoFocus aria-label="Name" />}</Opener>);
    const opener = openOuter();
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
    fireEvent.keyDown(screen.getByLabelText("Name"), { key: "Escape" });
    expect(document.activeElement).toBe(opener);
  });

  it("keeps Tab inside", () => {
    render(<Opener />);
    openOuter();
    const [first, last] = [screen.getByRole("button", { name: "Close" }), screen.getByRole("button", { name: "Vanish" })];
    last.focus();
    fireEvent.keyDown(last, { key: "Tab" });
    expect(document.activeElement).toBe(first);
    fireEvent.keyDown(first, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(last);
  });

  it("closes alone on Escape and on its backdrop, not the menu it was opened from", () => {
    const onMenuClose = vi.fn();
    render(<Menu onMenuClose={onMenuClose}><Opener /></Menu>);
    openOuter();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onMenuClose).not.toHaveBeenCalled();

    openOuter();
    const backdrop = screen.getByRole("dialog").parentElement!;
    fireEvent.mouseDown(backdrop);
    // The press alone does not: its click would land on what is underneath.
    expect(screen.getByRole("dialog")).not.toBeNull();
    fireEvent.click(backdrop);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onMenuClose).not.toHaveBeenCalled();
  });

  it("stays when a selection is dragged past its edge", () => {
    render(<Opener />);
    openOuter();
    const dialog = screen.getByRole("dialog");
    fireEvent.mouseDown(dialog);
    fireEvent.click(dialog.parentElement!);
    expect(dialog.isConnected).toBe(true);
  });

  it("still closes alone on Escape when the focused button has gone", () => {
    const onMenuClose = vi.fn();
    render(<Menu onMenuClose={onMenuClose}><Opener /></Menu>);
    openOuter();
    const vanish = screen.getByRole("button", { name: "Vanish" });
    vanish.focus();
    act(() => vanish.click());
    expect(document.activeElement).toBe(document.body);
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onMenuClose).not.toHaveBeenCalled();
  });

  it("leaves Escape to a dialog inside it", () => {
    function Confirming() {
      const { requestConfirm, confirmDialog } = useConfirmDialog();
      return (
        <>
          <button type="button" onClick={() => requestConfirm({ title: "Sure?", body: "", confirmLabel: "Yes", tone: "danger", onConfirm: () => {} })}>Ask</button>
          {confirmDialog}
        </>
      );
    }
    render(<Opener>{() => <Confirming />}</Opener>);
    openOuter();
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    fireEvent.keyDown(screen.getByRole("button", { name: "Cancel" }), { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Sure?" })).toBeNull();
    expect(screen.getByRole("dialog", { name: "Outer" })).not.toBeNull();
  });

  it("is a sheet on the phone layout and a centred dialog elsewhere", () => {
    const { unmount } = render(<Opener />);
    openOuter();
    expect(screen.getByRole("dialog").parentElement?.className).toContain("items-center");
    unmount();
    setPhone(true);
    render(<Opener />);
    openOuter();
    expect(screen.getByRole("dialog").parentElement?.className).toContain("items-end");
    expect(screen.getByRole("dialog")?.className).toContain("rounded-t-[1.4rem]");
  });
});
