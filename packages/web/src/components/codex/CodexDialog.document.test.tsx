import { useEffect, useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { CodexDialog } from "./CodexDialog";

/**
 * Next.js mounts the page on `document`, so React listens on the same node as
 * the tab bar's menu, and `stopPropagation` does not keep an event from the
 * menu. In a file of its own: once React has rendered into an ordinary
 * container, a later root on `document` gets no events.
 */

function Menu({ onMenuClose }: { onMenuClose: () => void }) {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") onMenuClose(); };
    document.addEventListener("keydown", key);
    document.addEventListener("mousedown", onMenuClose);
    return () => {
      document.removeEventListener("keydown", key);
      document.removeEventListener("mousedown", onMenuClose);
    };
  }, [onMenuClose]);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>Open</button>
      {open && <CodexDialog title="Codex logins" onClose={() => setOpen(false)}>List</CodexDialog>}
    </>
  );
}

it("closes alone where React itself listens on document, as in the app", () => {
  const onMenuClose = vi.fn();
  render(<html lang="en"><body><Menu onMenuClose={onMenuClose} /></body></html>, { container: document });
  fireEvent.click(screen.getByRole("button", { name: "Open" }));
  fireEvent.mouseDown(screen.getByRole("dialog"));
  expect(onMenuClose).not.toHaveBeenCalled();
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(onMenuClose).not.toHaveBeenCalled();
  // The menu's own listeners do work here.
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(onMenuClose).toHaveBeenCalledTimes(1);
});
