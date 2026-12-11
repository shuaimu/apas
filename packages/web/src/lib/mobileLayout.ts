"use client";

// The rule and the device test are in ./touchLayout, which the server-rendered
// layout also imports; this file is the client side.
import { useEffect, useState } from "react";
import { NARROW_LAYOUT_QUERY, TOUCH_LAYOUT_CLASS } from "./touchLayout";

export { NARROW_LAYOUT_QUERY, TOUCH_LAYOUT_CLASS };

/** Whether the inline script marked this page as a touch device. */
export function isTouchLayout(): boolean {
  if (typeof document === "undefined") return false;
  return document.documentElement.classList.contains(TOUCH_LAYOUT_CLASS);
}

function isNarrow(): boolean {
  if (typeof window === "undefined") return false;
  if (typeof window.matchMedia === "function") {
    return window.matchMedia(NARROW_LAYOUT_QUERY).matches;
  }
  return window.innerWidth < 768;
}

/** Whether the phone layout applies now. */
export function usesMobileLayout(): boolean {
  return isTouchLayout() || isNarrow();
}

/**
 * The phone layout or not, following the window's width. Starts false on the
 * server and in the first render, as the page's width check it replaces did,
 * unless `readOnFirstRender` asks for the answer at once; only a component
 * that is never rendered on the server may ask.
 */
export function useMobileLayout(readOnFirstRender = false): boolean {
  const [mobile, setMobile] = useState(() => readOnFirstRender && usesMobileLayout());

  useEffect(() => {
    const update = () => setMobile(usesMobileLayout());
    update();
    const query = typeof window.matchMedia === "function"
      ? window.matchMedia(NARROW_LAYOUT_QUERY)
      : null;
    if (query && typeof query.addEventListener === "function") {
      query.addEventListener("change", update);
      return () => query.removeEventListener("change", update);
    }
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, []);

  return mobile;
}
