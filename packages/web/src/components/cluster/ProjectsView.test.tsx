import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TOUCH_LAYOUT_CLASS } from "@/lib/mobileLayout";
import { ProjectsView } from "./ProjectsView";

// Every window here is a wide one: the list and the panel sit side by side,
// unless the device is a phone or tablet (lib/touchLayout.ts).
function wideWindow() {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(min-width: 1024px)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
}

function view(selectedId: string | null) {
  return (
    <ProjectsView
      sharedView={false}
      projects={[]}
      load="loaded"
      userId="me"
      openState={{ supported: true, machines: [], sessions: [] }}
      selectedId={selectedId}
      onSelect={vi.fn()}
      onClear={vi.fn()}
      onDeleted={vi.fn()}
      detail={null}
      detailUsage={null}
      detailLoading={true}
      projectError={null}
      projectNotice={null}
      usagePeriod="last_7d"
      onUsagePeriod={vi.fn()}
      profiles={[]}
      clusterPolicy={null}
      write={vi.fn()}
      requestConfirm={vi.fn()}
      request={vi.fn()}
    />
  );
}

describe("choosing a project in the cluster's project list", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    document.documentElement.classList.remove(TOUCH_LAYOUT_CLASS);
  });

  it("leaves focus on the list beside the panel on a wide desktop window", () => {
    wideWindow();
    const { rerender } = render(view(null));
    rerender(view("p1"));
    expect(document.activeElement).not.toBe(screen.getByRole("region", { name: "Selected project" }));
  });

  it("moves focus to the panel on a wide tablet, where the panel replaces the list", () => {
    wideWindow();
    document.documentElement.classList.add(TOUCH_LAYOUT_CLASS);
    const { rerender } = render(view(null));
    rerender(view("p1"));
    expect(document.activeElement).toBe(screen.getByRole("region", { name: "Selected project" }));
  });
});
