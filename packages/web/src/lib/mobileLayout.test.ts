import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { TOUCH_LAYOUT_CLASS, useMobileLayout, usesMobileLayout } from "./mobileLayout";

function setWidth(width: number) {
  Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
}

describe("the phone layout", () => {
  const priorWidth = window.innerWidth;
  afterEach(() => {
    document.documentElement.classList.remove(TOUCH_LAYOUT_CLASS);
    setWidth(priorWidth);
  });

  it("applies to a narrow window and not to a wide desktop one", () => {
    setWidth(390);
    expect(usesMobileLayout()).toBe(true);
    setWidth(1024);
    expect(usesMobileLayout()).toBe(false);
  });

  it("applies to a wide touch device, such as an iPad mini or an opened iPhone Duo", () => {
    setWidth(1180);
    document.documentElement.classList.add(TOUCH_LAYOUT_CLASS);
    expect(usesMobileLayout()).toBe(true);
    const { result } = renderHook(() => useMobileLayout());
    expect(result.current).toBe(true);
  });

  it("follows the window when it narrows", () => {
    setWidth(1024);
    const { result } = renderHook(() => useMobileLayout());
    expect(result.current).toBe(false);
    act(() => {
      setWidth(500);
      window.dispatchEvent(new Event("resize"));
    });
    expect(result.current).toBe(true);
  });

  it("answers on the first render only when asked to", () => {
    setWidth(390);
    let first: boolean | undefined;
    renderHook(() => {
      const value = useMobileLayout(true);
      if (first === undefined) first = value;
      return value;
    });
    expect(first).toBe(true);
  });
});
