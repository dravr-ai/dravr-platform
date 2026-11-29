// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Native HTML5 drag and drop for the Plan tab at lg — a session dragged to another date, an idea dragged onto one — with the payload held in context
// ABOUTME: The provider owns the polite live region naming the date under the pointer; below lg it is off and the editor's « Jour » field is the only path (carnet#1843)

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type DragEvent,
  type DragEventHandler,
  type ReactNode,
} from 'react';
import { useTranslation } from '@pierre/i18n';
import { PLAN_SELF_KEYS, formatCivilDate } from '@pierre/ui-logic';
import type { PlanDragPayload } from './types';

/** The date the live region names: « lundi 1 décembre ». */
const SPOKEN_DATE: Intl.DateTimeFormatOptions = { weekday: 'long', day: 'numeric', month: 'long' };

interface PlanDragState {
  enabled: boolean;
  /** What is being dragged, once the drag has started; drives the targets' look. */
  payload: PlanDragPayload | null;
  /** The date under the pointer, when it is one a drop can land on or one that refuses it. */
  overDate: string | null;
  /** The payload the instant a drag starts, before `payload` has rendered (the handlers read this). */
  current: () => PlanDragPayload | null;
  /** Which drag this is: a target's enter/leave count belongs to one drag and restarts with the next. */
  generation: () => number;
  begin: (payload: PlanDragPayload) => void;
  end: () => void;
  enter: (date: string, droppable: boolean) => void;
  leave: (date: string) => void;
  drop: (payload: PlanDragPayload, toDate: string) => void;
}

const NO_DRAG: PlanDragState = {
  enabled: false,
  payload: null,
  overDate: null,
  current: () => null,
  generation: () => 0,
  begin: () => undefined,
  end: () => undefined,
  enter: () => undefined,
  leave: () => undefined,
  drop: () => undefined,
};

const PlanDragContext = createContext<PlanDragState>(NO_DRAG);

interface PlanDragProviderProps {
  /** Whether dragging is on: from `lg`. Off, every source is not draggable and every target is inert. */
  enabled: boolean;
  /** A payload let go on a date that takes it; never called for a refused date or a session's own date. */
  onDrop: (payload: PlanDragPayload, toDate: string) => void;
  children: ReactNode;
}

export function PlanDragProvider({ enabled, onDrop, children }: PlanDragProviderProps) {
  const { t, language } = useTranslation();
  const [payload, setPayload] = useState<PlanDragPayload | null>(null);
  const [overDate, setOverDate] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState('');
  const currentRef = useRef<PlanDragPayload | null>(null);
  const generationRef = useRef(0);
  const onDropRef = useRef(onDrop);
  useEffect(() => {
    onDropRef.current = onDrop;
  }, [onDrop]);

  const end = useCallback(() => {
    currentRef.current = null;
    setPayload(null);
    setOverDate(null);
    setAnnouncement('');
  }, []);

  const begin = useCallback((next: PlanDragPayload) => {
    currentRef.current = next;
    generationRef.current += 1;
    // Chrome cancels a drag whose source changes in the DOM during dragstart, so the
    // targets' look renders on the next tick; the handlers read the ref meanwhile.
    window.setTimeout(() => {
      if (currentRef.current === next) setPayload(next);
    }, 0);
  }, []);

  const enter = useCallback(
    (date: string, droppable: boolean) => {
      setOverDate(date);
      const spoken = formatCivilDate(date, language, SPOKEN_DATE);
      setAnnouncement(t(droppable ? PLAN_SELF_KEYS.drag.over : PLAN_SELF_KEYS.drag.blocked, { date: spoken }));
    },
    [language, t],
  );

  const leave = useCallback((date: string) => {
    setOverDate((over) => (over === date ? null : over));
  }, []);

  const drop = useCallback(
    (dropped: PlanDragPayload, toDate: string) => {
      end();
      onDropRef.current(dropped, toDate);
    },
    [end],
  );

  // A source unmounted mid-drag (a re-read moved it) never gets its dragend; a drop
  // or dragend anywhere in the window still closes the drag.
  useEffect(() => {
    if (payload === null) return undefined;
    window.addEventListener('dragend', end);
    window.addEventListener('drop', end);
    return () => {
      window.removeEventListener('dragend', end);
      window.removeEventListener('drop', end);
    };
  }, [payload, end]);

  // Turning dragging off (the window narrowed below lg) drops whatever was in flight.
  useEffect(() => {
    if (!enabled) end();
  }, [enabled, end]);

  const state = useMemo<PlanDragState>(
    () => ({
      enabled,
      payload: enabled ? payload : null,
      overDate: enabled ? overDate : null,
      current: () => (enabled ? currentRef.current : null),
      generation: () => generationRef.current,
      begin,
      end,
      enter,
      leave,
      drop,
    }),
    [enabled, payload, overDate, begin, end, enter, leave, drop],
  );

  return (
    <PlanDragContext.Provider value={state}>
      {children}
      <div aria-live="polite" aria-atomic="true" className="sr-only" data-testid="plan-drag-live">
        {announcement}
      </div>
    </PlanDragContext.Provider>
  );
}

/**
 * The picture under the pointer: the session's or idea's name on a plain card,
 * never a live copy of the source (which would carry its transforms and motion).
 * It must sit in the document while `setDragImage` reads it, then goes.
 */
function setStaticDragImage(event: DragEvent, title: string): void {
  const transfer = event.dataTransfer;
  if (transfer === null || transfer === undefined || typeof transfer.setDragImage !== 'function') return;
  const image = document.createElement('div');
  image.textContent = title;
  image.setAttribute('aria-hidden', 'true');
  image.className =
    'pointer-events-none max-w-64 truncate rounded-lg border ghost-border bg-surface-container-lowest px-3 py-1.5 text-sm font-medium text-on-surface dark:bg-surface-container-high';
  image.style.position = 'fixed';
  image.style.top = '-1000px';
  image.style.left = '0';
  document.body.appendChild(image);
  transfer.setDragImage(image, 16, 16);
  window.setTimeout(() => image.remove(), 0);
}

/** A session or an idea that can be picked up; `null` (or dragging off) makes it an ordinary element. */
export function useDragSource(payload: PlanDragPayload | null): {
  draggable: boolean;
  onDragStart: DragEventHandler;
  onDragEnd: DragEventHandler;
} {
  const drag = useContext(PlanDragContext);
  const draggable = drag.enabled && payload !== null;
  const onDragStart = useCallback<DragEventHandler>(
    (event) => {
      if (!draggable || payload === null) {
        event.preventDefault();
        return;
      }
      event.stopPropagation();
      const transfer = event.dataTransfer;
      if (transfer !== null && transfer !== undefined) {
        transfer.effectAllowed = payload.kind === 'session' ? 'move' : 'copy';
        // Firefox starts no drag without data; the title is all another window could use.
        transfer.setData('text/plain', payload.title);
      }
      setStaticDragImage(event, payload.title);
      drag.begin(payload);
    },
    [draggable, payload, drag],
  );
  const onDragEnd = useCallback<DragEventHandler>(() => {
    drag.end();
  }, [drag]);
  return { draggable, onDragStart, onDragEnd };
}

/**
 * A date a drag can be let go on. `canDrop` is the date's own rule (not past,
 * not full); a session's own date is never a target — dropping it there does
 * nothing, and the date is not marked as under the pointer.
 */
export function useDropTarget(
  date: string,
  canDrop: boolean,
): {
  dropProps: {
    onDragEnter: DragEventHandler;
    onDragOver: DragEventHandler;
    onDragLeave: DragEventHandler;
    onDrop: DragEventHandler;
  };
  isOver: boolean;
  isDragging: boolean;
} {
  const drag = useContext(PlanDragContext);
  // dragenter and dragleave fire for every child the pointer crosses: count them so
  // the date stays « under the pointer » until the pointer leaves the date itself.
  // The count belongs to one drag: a drag that ended elsewhere leaves nothing behind.
  const counted = useRef({ generation: -1, depth: 0 });
  const depth = (): { generation: number; depth: number } => {
    const generation = drag.generation();
    if (counted.current.generation !== generation) counted.current = { generation, depth: 0 };
    return counted.current;
  };

  const ownDate = (payload: PlanDragPayload): boolean => payload.kind === 'session' && payload.date === date;

  const onDragEnter: DragEventHandler = (event) => {
    const payload = drag.current();
    if (payload === null || ownDate(payload)) return;
    if (canDrop) event.preventDefault();
    const count = depth();
    count.depth += 1;
    if (count.depth === 1) drag.enter(date, canDrop);
  };

  const onDragOver: DragEventHandler = (event) => {
    const payload = drag.current();
    if (payload === null || ownDate(payload)) return;
    const transfer = event.dataTransfer;
    if (!canDrop) {
      if (transfer !== null && transfer !== undefined) transfer.dropEffect = 'none';
      return;
    }
    // Only a cancelled dragover lets the browser drop here.
    event.preventDefault();
    if (transfer !== null && transfer !== undefined) transfer.dropEffect = payload.kind === 'session' ? 'move' : 'copy';
  };

  const onDragLeave: DragEventHandler = () => {
    const payload = drag.current();
    const count = depth();
    if (payload === null || ownDate(payload) || count.depth === 0) return;
    count.depth -= 1;
    if (count.depth === 0) drag.leave(date);
  };

  const onDrop: DragEventHandler = (event) => {
    const payload = drag.current();
    depth().depth = 0;
    if (payload === null) return;
    event.preventDefault();
    if (!canDrop || ownDate(payload)) {
      drag.end();
      return;
    }
    drag.drop(payload, date);
  };

  const payload = drag.payload;
  const isDragging = payload !== null;
  const isOver = isDragging && drag.overDate === date && !ownDate(payload);
  return { dropProps: { onDragEnter, onDragOver, onDragLeave, onDrop }, isOver, isDragging };
}
