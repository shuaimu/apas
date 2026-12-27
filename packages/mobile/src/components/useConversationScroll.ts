import { useCallback, useLayoutEffect, useRef } from "react";
import type { FlatList, NativeScrollEvent, NativeSyntheticEvent } from "react-native";
import type { CodeEvent } from "@apas/protocol";

import { readConversationPosition, saveConversationPosition, type ConversationPosition } from "@/storage/cache";

interface Place {
  position: ConversationPosition;
  dirty: boolean;
}

export function useConversationScroll(sessionId: string, paneId: number | null, hasEvents: boolean, linkedEvent: boolean) {
  const timeline = useRef<FlatList<CodeEvent>>(null);
  const places = useRef(new Map<string, Place>());
  const key = `${sessionId}:${paneId}`;
  const restoring = useRef(false);

  // Only a scroll in this list can dirty its position. Briefly visiting an
  // empty pane or leaving before SQLite answers must not write a default.
  const persist = useCallback(() => {
    const place = places.current.get(key);
    if (paneId === null || !place?.dirty) return;
    place.dirty = false;
    void saveConversationPosition(sessionId, paneId, place.position).catch(() => {
      // Keep the in-memory position even if persistence is unavailable.
      place.dirty = true;
    });
  }, [key, paneId, sessionId]);

  const applyPosition = useCallback(() => {
    const position = places.current.get(key)?.position;
    if (!hasEvents || !position || linkedEvent) return;
    if (position.followNewest) timeline.current?.scrollToEnd({ animated: false });
    else if (restoring.current) timeline.current?.scrollToOffset({ offset: position.offset, animated: false });
  }, [hasEvents, key, linkedEvent]);

  useLayoutEffect(() => {
    if (paneId === null || !hasEvents) return;
    let active = true;
    restoring.current = !linkedEvent;
    if (!linkedEvent) {
      // Switching back can beat the preceding SQLite write. The most recent
      // scroll on this screen takes precedence over any cached value.
      if (places.current.has(key)) applyPosition();
      else void readConversationPosition(sessionId, paneId).catch(() => null).then((saved) => {
        if (!active || !restoring.current || places.current.has(key)) return;
        places.current.set(key, { position: saved ?? { offset: 0, followNewest: true }, dirty: false });
        applyPosition();
      });
    }
    return () => {
      active = false;
      persist();
    };
  }, [applyPosition, hasEvents, key, linkedEvent, paneId, persist, sessionId]);

  const remember = (event: NativeSyntheticEvent<NativeScrollEvent>) => {
    if (paneId === null || !hasEvents) return;
    const { contentOffset, contentSize, layoutMeasurement } = event.nativeEvent;
    const offset = Math.max(0, contentOffset.y);
    // FlatList measures in batches. A clamped offset during restoration is
    // not a user scroll. A drag always takes control, even during a read.
    const bottom = Math.max(0, contentSize.height - layoutMeasurement.height);
    if (restoring.current) {
      const saved = places.current.get(key)?.position;
      if (!saved && offset === 0) return;
      if (saved && !saved.followNewest && bottom < saved.offset && offset >= bottom) return;
    }
    restoring.current = false;
    const followNewest = bottom - offset <= 72;
    places.current.set(key, { position: { offset, followNewest }, dirty: true });
  };

  return {
    key,
    timeline,
    persist,
    remember,
    onScrollBeginDrag: () => { restoring.current = false; },
    onContentSizeChange: applyPosition,
  };
}
