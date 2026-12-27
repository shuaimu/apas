"use client";

import { useEffectEvent, useLayoutEffect, useRef, type ReactNode } from "react";

const STORAGE_PREFIX = "apas_mobile_activity_scroll:";
const BOTTOM_FOLLOW_THRESHOLD_PX = 72;

interface Position {
  scrollTop: number;
  followNewest: boolean;
}

function readPosition(key: string): Position | null {
  try {
    const raw = window.localStorage.getItem(STORAGE_PREFIX + key);
    if (!raw) return null;
    const saved = JSON.parse(raw) as Partial<Position>;
    if (typeof saved.scrollTop !== "number" || !Number.isFinite(saved.scrollTop) || saved.scrollTop < 0) return null;
    return { scrollTop: saved.scrollTop, followNewest: saved.followNewest === true };
  } catch {
    return null;
  }
}

interface Props {
  conversationKey: string | null;
  visible: boolean;
  firstMessage?: string;
  lastMessage?: string;
  count: number;
  onFollowChange: (followNewest: boolean) => void;
  children: ReactNode;
}

export function MobileActivityLog({ conversationKey, visible, firstMessage, lastMessage, count, onFollowChange, children }: Props) {
  const log = useRef<HTMLDivElement>(null);
  const positions = useRef(new Map<string, Position>());
  const restoring = useRef(false);
  const activeKey = visible && count > 0 ? conversationKey : null;
  const followChanged = useEffectEvent(onFollowChange);

  // Capture the position while this pane owns the log. A cleanup that reads
  // the DOM can see the next pane's scrollTop or an empty, hidden viewport.
  useLayoutEffect(() => {
    const element = log.current;
    if (!element || !activeKey) return;
    const position = positions.current.get(activeKey) ?? readPosition(activeKey) ?? { scrollTop: 0, followNewest: true };
    positions.current.set(activeKey, position);
    restoring.current = !position.followNewest;
    if (restoring.current) followChanged(false);

    let timer: ReturnType<typeof setTimeout> | undefined;
    const save = () => {
      clearTimeout(timer);
      timer = undefined;
      try {
        window.localStorage.setItem(STORAGE_PREFIX + activeKey, JSON.stringify(position));
      } catch {
        // Keep positions in memory even when the browser refuses storage.
      }
    };
    const remember = () => {
      const bottom = Math.max(0, element.scrollHeight - element.clientHeight);
      const top = Math.max(0, Math.min(element.scrollTop, bottom));
      // The first batch can be shorter than the saved offset. Don't treat
      // a browser-clamped restore as a request to follow the newest reply.
      if (restoring.current && top === bottom && bottom < position.scrollTop) return;
      restoring.current = false;
      position.scrollTop = top;
      const followNewest = bottom - position.scrollTop <= BOTTOM_FOLLOW_THRESHOLD_PX;
      if (followNewest !== position.followNewest) {
        position.followNewest = followNewest;
        followChanged(followNewest);
      }
      clearTimeout(timer);
      timer = setTimeout(save, 150);
    };
    element.addEventListener("scroll", remember);
    window.addEventListener("pagehide", save);
    return () => {
      element.removeEventListener("scroll", remember);
      window.removeEventListener("pagehide", save);
      if (timer !== undefined) save();
    };
  }, [activeKey]);

  // Retry a clamped restore as history arrives. Once the reader scrolls,
  // only a pane left at the bottom should follow live output.
  useLayoutEffect(() => {
    const element = log.current;
    const position = activeKey && positions.current.get(activeKey);
    if (!element || !position || (!position.followNewest && !restoring.current)) return;
    const bottom = Math.max(0, element.scrollHeight - element.clientHeight);
    element.scrollTop = position.followNewest ? bottom : Math.min(position.scrollTop, bottom);
    restoring.current = !position.followNewest && position.scrollTop > bottom;
  }, [activeKey, firstMessage, lastMessage, count]);

  return (
    <div key={conversationKey} ref={log} role="log" aria-label="Conversation activity" className="min-h-0 flex-1 overflow-y-auto px-4 pb-4">
      {children}
    </div>
  );
}
