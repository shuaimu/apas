"use client";

import { useEffect, useId, useRef, useState, type ReactNode, type SyntheticEvent } from "react";
import { X } from "lucide-react";
import { useMobileLayout } from "@/lib/mobileLayout";

// Buttons and fields of the Codex login screens. On the phone layout, which
// every phone and tablet gets at any width (`md:` does not apply there), a
// button is 44px tall and a field's text at least 16px, so iOS does not zoom.
const buttonShape = "inline-flex h-11 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-md border px-4 text-sm font-medium transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-blue-500 disabled:cursor-not-allowed disabled:opacity-50 md:h-8 md:rounded md:px-2.5 md:text-xs";

export const codexButton = `${buttonShape} border-gray-300 bg-white text-gray-700 hover:bg-gray-50 disabled:hover:bg-white dark:border-gray-600 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700 dark:disabled:hover:bg-gray-800`;
export const codexPrimaryButton = `${buttonShape} border-blue-600 bg-blue-600 text-white hover:bg-blue-700 disabled:hover:bg-blue-600 dark:border-blue-500 dark:bg-blue-600 dark:hover:bg-blue-500 dark:disabled:hover:bg-blue-600`;
export const codexDangerButton = `${buttonShape} border-red-300 bg-white text-red-700 hover:bg-red-50 disabled:hover:bg-white dark:border-red-800 dark:bg-gray-800 dark:text-red-300 dark:hover:bg-red-950/40 dark:disabled:hover:bg-gray-800`;
export const codexField = "h-11 w-full min-w-0 rounded-md border border-gray-300 bg-white px-3 text-base text-gray-900 focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 disabled:opacity-60 dark:border-gray-600 dark:bg-gray-900 dark:text-gray-100 md:h-8 md:rounded md:px-2 md:text-sm";
export const codexMuted = "text-sm text-gray-500 dark:text-gray-400 md:text-xs";
export const codexError = "text-sm text-red-700 dark:text-red-300 md:text-xs";

const FOCUSABLE = "a[href], button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled])";

/** Keep an event from the menu or sheet this dialog was opened from. Next.js
 *  hydrates `document`, so React's listener sits on the same node as a menu's
 *  own `document` listener, which `stopPropagation` alone does not stop. */
function keepInside(event: SyntheticEvent) {
  event.stopPropagation();
  event.nativeEvent.stopImmediatePropagation();
}

/**
 * The frame of the Codex login screens: a dialog on the desktop, a bottom
 * sheet on the phone layout. Render it only while it is open: it takes focus
 * when mounted and gives it back when unmounted.
 *
 * It can be rendered inside a menu, a sheet or another dialog, and is not a
 * portal. Escape and a press on the backdrop close this one only: neither
 * reaches what is underneath, and a key that a dialog inside this one has
 * handled is left alone.
 */
export function CodexDialog({ title, onClose, children }: {
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const sheet = useMobileLayout(true);
  const titleId = useId();
  const overlay = useRef<HTMLDivElement | null>(null);
  const panel = useRef<HTMLDivElement | null>(null);
  const pressedBackdrop = useRef(false);
  // Read in the first render: a field inside takes focus before any effect of
  // this component runs, and would be taken for the opener.
  const [opener] = useState(() => document.activeElement instanceof HTMLElement ? document.activeElement : null);

  useEffect(() => {
    const enclosing = overlay.current?.parentElement?.closest<HTMLElement>('[role="dialog"]') ?? null;
    // A child that took focus as it mounted, such as a name field, keeps it.
    if (!panel.current?.contains(document.activeElement)) panel.current?.focus();
    return () => {
      opener?.focus();
      // The button that opened this may be gone: "Sign in" is, after a
      // sign-in. The dialog around it then keeps the keyboard.
      if (opener && document.activeElement !== opener) enclosing?.focus();
    };
  }, [opener]);

  // A button that is gone once it has done its work, such as the one that
  // asks for a code, leaves the focus on the page itself. Keys then no longer
  // pass through this dialog, and Escape would close what is underneath.
  const close = useRef(onClose);
  useEffect(() => { close.current = onClose; }, [onClose]);
  useEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      if (document.activeElement !== document.body || panel.current?.querySelector('[role="dialog"]')) return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopImmediatePropagation();
        close.current();
      } else if (event.key === "Tab") {
        panel.current?.focus();
      }
    };
    document.addEventListener("keydown", handleKey, true);
    return () => document.removeEventListener("keydown", handleKey, true);
  }, []);

  return (
    <div
      ref={overlay}
      className={`fixed inset-0 z-[100] flex justify-center bg-black/45 ${sheet ? "items-end" : "items-center p-4"}`}
      // Closed by the click and not by the press: after a press that removed
      // this backdrop, the click would land on the sheet's underneath. The
      // press must start here too, so selecting the code past the edge of the
      // dialog does not close it.
      onMouseDown={(event) => {
        pressedBackdrop.current = event.target === event.currentTarget;
        keepInside(event);
      }}
      onClick={(event) => {
        event.stopPropagation();
        if (pressedBackdrop.current && event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={panel}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className={`flex w-full flex-col overflow-hidden border-gray-200 bg-white text-gray-900 shadow-xl outline-none dark:border-gray-700 dark:bg-gray-800 dark:text-gray-100 ${sheet
          ? "max-h-[92dvh] rounded-t-[1.4rem] border-t"
          : "max-h-full max-w-lg rounded-lg border"}`}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            keepInside(event);
            if (event.defaultPrevented) return;
            event.preventDefault();
            onClose();
            return;
          }
          if (event.key !== "Tab" || event.defaultPrevented) return;
          const stops = Array.from(panel.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? []);
          if (stops.length === 0) return;
          const first = stops[0];
          const last = stops[stops.length - 1];
          const active = document.activeElement;
          // Only the two ends are turned round: in between, the browser's own
          // order is right, also for a group of radio buttons.
          if (event.shiftKey ? active === first || active === panel.current : active === last) {
            event.preventDefault();
            (event.shiftKey ? last : first).focus();
          }
        }}
      >
        <div className="flex shrink-0 items-start justify-between gap-2 px-4 pt-4">
          <h2 id={titleId} className="min-w-0 break-words py-1 text-lg font-semibold leading-snug md:text-sm">{title}</h2>
          <button
            type="button"
            aria-label="Close"
            onClick={onClose}
            className="-mr-2 -mt-1 flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-gray-500 hover:bg-gray-100 focus-visible:outline-2 focus-visible:outline-blue-500 dark:text-gray-400 dark:hover:bg-gray-700 md:h-8 md:w-8"
          >
            <X aria-hidden="true" className="h-5 w-5 md:h-4 md:w-4" />
          </button>
        </div>
        <div className={`min-h-0 overflow-y-auto overscroll-contain px-4 pt-2 ${sheet ? "pb-[max(1rem,env(safe-area-inset-bottom))]" : "pb-4"}`}>
          {children}
        </div>
      </div>
    </div>
  );
}
