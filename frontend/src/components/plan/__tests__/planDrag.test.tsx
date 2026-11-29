// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Plan tab's native drag and drop — what a source hands the browser, which dates take a drop, what the live region says, when onDrop fires
// ABOUTME: Pins a session's own date as no target, a refused date as announced but never dropped on, the static drag image, and dragging off below lg (carnet#1843)

import { describe, it, expect, vi } from 'vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { i18n } from '@pierre/i18n';
import type { SessionExpect } from '@pierre/shared-types';
import { PLAN_SELF_KEYS } from '@pierre/ui-logic';
import { PlanDragProvider, useDragSource, useDropTarget } from '../planDrag';
import type { PlanDragPayload } from '../types';

const EXPECT: SessionExpect = { sport: 'ride', workout: 'Endurance ride' };
const SESSION_DATE = '2026-11-30';
const SESSION: PlanDragPayload = { kind: 'session', date: SESSION_DATE, position: 0, expect: EXPECT, title: 'Endurance ride' };
const IDEA: PlanDragPayload = { kind: 'idea', build: { family: 'threshold', sport: 'ride' }, title: 'Threshold 3 × 10' };

/** Tuesday 1 December 2026, as the live region speaks it in English. */
const OPEN_DATE = '2026-12-01';
const OPEN_SPOKEN = 'Tuesday, December 1';
const FULL_DATE = '2026-12-02';
const FULL_SPOKEN = 'Wednesday, December 2';

function transfer() {
  return {
    effectAllowed: 'uninitialized',
    dropEffect: 'none',
    setData: vi.fn(),
    getData: vi.fn(() => ''),
    setDragImage: vi.fn(),
    types: [] as string[],
  };
}

function Source({ payload, testId = 'source' }: { payload: PlanDragPayload | null; testId?: string }) {
  const source = useDragSource(payload);
  return (
    <div data-testid={testId} draggable={source.draggable} onDragStart={source.onDragStart} onDragEnd={source.onDragEnd}>
      {payload?.title ?? 'nothing'}
    </div>
  );
}

function Target({ date, canDrop }: { date: string; canDrop: boolean }) {
  const { dropProps, isOver, isDragging } = useDropTarget(date, canDrop);
  return (
    <div data-testid={`target-${date}`} data-over={String(isOver)} data-dragging={String(isDragging)} {...dropProps}>
      <span data-testid={`child-${date}`}>{date}</span>
    </div>
  );
}

function renderBoard({
  enabled = true,
  payload = SESSION,
  onDrop = vi.fn(),
}: { enabled?: boolean; payload?: PlanDragPayload | null; onDrop?: (p: PlanDragPayload, toDate: string) => void } = {}) {
  render(
    <PlanDragProvider enabled={enabled} onDrop={onDrop}>
      <Source payload={payload} />
      <Target date={SESSION_DATE} canDrop />
      <Target date={OPEN_DATE} canDrop />
      <Target date={FULL_DATE} canDrop={false} />
    </PlanDragProvider>,
  );
  return { onDrop, live: screen.getByTestId('plan-drag-live') };
}

/** The targets' look renders a tick after dragstart (Chrome cancels a drag whose source changes during it). */
async function nextTick() {
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
}

async function startDrag(data = transfer()) {
  fireEvent.dragStart(screen.getByTestId('source'), { dataTransfer: data });
  await nextTick();
  return data;
}

describe('PlanDragProvider', () => {
  it('owns a polite, atomic live region a screen reader hears and nobody sees', () => {
    const { live } = renderBoard();
    expect(live).toHaveAttribute('aria-live', 'polite');
    expect(live).toHaveAttribute('aria-atomic', 'true');
    expect(live).toHaveClass('sr-only');
    expect(live).toHaveTextContent('');
  });

  it('hands the browser a moving session, its name and a static drag image', async () => {
    renderBoard();
    const source = screen.getByTestId('source');
    expect(source).toHaveAttribute('draggable', 'true');
    const data = transfer();
    fireEvent.dragStart(source, { dataTransfer: data });
    expect(data.effectAllowed).toBe('move');
    expect(data.setData).toHaveBeenCalledWith('text/plain', 'Endurance ride');
    expect(data.setDragImage).toHaveBeenCalledTimes(1);
    const image = data.setDragImage.mock.calls[0][0] as HTMLElement;
    expect(image.textContent).toBe('Endurance ride');
    expect(image).toHaveAttribute('aria-hidden', 'true');
    // A plain card, not a copy of the source: no transform or transition rides on it.
    expect(image.className).not.toMatch(/transition|animate|transform/);
    expect(document.body.contains(image)).toBe(true);
    await nextTick();
    expect(document.body.contains(image)).toBe(false);
  });

  it('copies an idea onto a date rather than moving it', async () => {
    const onDrop = vi.fn();
    renderBoard({ payload: IDEA, onDrop });
    const data = await startDrag();
    expect(data.effectAllowed).toBe('copy');
    const target = screen.getByTestId(`target-${OPEN_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    fireEvent.dragOver(target, { dataTransfer: data });
    expect(data.dropEffect).toBe('copy');
    fireEvent.drop(target, { dataTransfer: data });
    expect(onDrop).toHaveBeenCalledWith(IDEA, OPEN_DATE);
  });

  it('marks every target while a drag is on, and none once it ends', async () => {
    renderBoard();
    expect(screen.getByTestId(`target-${OPEN_DATE}`)).toHaveAttribute('data-dragging', 'false');
    await startDrag();
    expect(screen.getByTestId(`target-${OPEN_DATE}`)).toHaveAttribute('data-dragging', 'true');
    expect(screen.getByTestId(`target-${FULL_DATE}`)).toHaveAttribute('data-dragging', 'true');
    fireEvent.dragEnd(screen.getByTestId('source'));
    expect(screen.getByTestId(`target-${OPEN_DATE}`)).toHaveAttribute('data-dragging', 'false');
  });

  it('lets a drop land on a date that takes it, names that date, and calls onDrop once', async () => {
    const { onDrop, live } = renderBoard();
    const data = await startDrag();
    const target = screen.getByTestId(`target-${OPEN_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    expect(target).toHaveAttribute('data-over', 'true');
    expect(live).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.drag.over, { date: OPEN_SPOKEN }));
    // Only a cancelled dragover lets the browser drop.
    expect(fireEvent.dragOver(target, { dataTransfer: data })).toBe(false);
    expect(data.dropEffect).toBe('move');
    fireEvent.drop(target, { dataTransfer: data });
    expect(onDrop).toHaveBeenCalledTimes(1);
    expect(onDrop).toHaveBeenCalledWith(SESSION, OPEN_DATE);
    expect(target).toHaveAttribute('data-over', 'false');
    expect(target).toHaveAttribute('data-dragging', 'false');
    expect(live).toHaveTextContent('');
  });

  it('announces a refused date and never drops on it', async () => {
    const { onDrop, live } = renderBoard();
    const data = await startDrag();
    const target = screen.getByTestId(`target-${FULL_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    expect(target).toHaveAttribute('data-over', 'true');
    expect(live).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.drag.blocked, { date: FULL_SPOKEN }));
    expect(fireEvent.dragOver(target, { dataTransfer: data })).toBe(true);
    expect(data.dropEffect).toBe('none');
    fireEvent.drop(target, { dataTransfer: data });
    expect(onDrop).not.toHaveBeenCalled();
  });

  it("does nothing for a session let go on its own date", async () => {
    const { onDrop, live } = renderBoard();
    const data = await startDrag();
    const own = screen.getByTestId(`target-${SESSION_DATE}`);
    fireEvent.dragEnter(own, { dataTransfer: data });
    expect(own).toHaveAttribute('data-over', 'false');
    expect(live).toHaveTextContent('');
    expect(fireEvent.dragOver(own, { dataTransfer: data })).toBe(true);
    fireEvent.drop(own, { dataTransfer: data });
    expect(onDrop).not.toHaveBeenCalled();
  });

  it('keeps a date under the pointer while the pointer crosses its children', async () => {
    renderBoard();
    const data = await startDrag();
    const target = screen.getByTestId(`target-${OPEN_DATE}`);
    const child = screen.getByTestId(`child-${OPEN_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    fireEvent.dragEnter(child, { dataTransfer: data });
    // Entering the child bubbles a dragenter to the date, then the date's own leave fires.
    fireEvent.dragLeave(target, { dataTransfer: data });
    expect(target).toHaveAttribute('data-over', 'true');
    fireEvent.dragLeave(child, { dataTransfer: data });
    expect(target).toHaveAttribute('data-over', 'false');
  });

  it('moves the announcement with the pointer from one date to the next', async () => {
    const { live } = renderBoard();
    const data = await startDrag();
    const open = screen.getByTestId(`target-${OPEN_DATE}`);
    const full = screen.getByTestId(`target-${FULL_DATE}`);
    fireEvent.dragEnter(open, { dataTransfer: data });
    // The next date's enter comes before the last one's leave.
    fireEvent.dragEnter(full, { dataTransfer: data });
    fireEvent.dragLeave(open, { dataTransfer: data });
    expect(open).toHaveAttribute('data-over', 'false');
    expect(full).toHaveAttribute('data-over', 'true');
    expect(live).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.drag.blocked, { date: FULL_SPOKEN }));
  });

  it('starts each drag with a clean count, whatever the last one left behind', async () => {
    renderBoard();
    let data = await startDrag();
    const target = screen.getByTestId(`target-${OPEN_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    // The drag ends elsewhere: this date never hears its leave.
    fireEvent.dragEnd(screen.getByTestId('source'));
    data = await startDrag();
    fireEvent.dragEnter(target, { dataTransfer: data });
    fireEvent.dragLeave(target, { dataTransfer: data });
    expect(target).toHaveAttribute('data-over', 'false');
  });

  it('closes the drag on a drop anywhere in the window, for a source a re-read unmounted', async () => {
    renderBoard();
    await startDrag();
    expect(screen.getByTestId(`target-${OPEN_DATE}`)).toHaveAttribute('data-dragging', 'true');
    act(() => {
      window.dispatchEvent(new Event('drop'));
    });
    expect(screen.getByTestId(`target-${OPEN_DATE}`)).toHaveAttribute('data-dragging', 'false');
  });

  it('turns every source and target inert below lg', async () => {
    const { onDrop, live } = renderBoard({ enabled: false });
    const source = screen.getByTestId('source');
    expect(source).toHaveAttribute('draggable', 'false');
    const data = transfer();
    expect(fireEvent.dragStart(source, { dataTransfer: data })).toBe(false);
    expect(data.setData).not.toHaveBeenCalled();
    await nextTick();
    const target = screen.getByTestId(`target-${OPEN_DATE}`);
    fireEvent.dragEnter(target, { dataTransfer: data });
    expect(fireEvent.dragOver(target, { dataTransfer: data })).toBe(true);
    fireEvent.drop(target, { dataTransfer: data });
    expect(target).toHaveAttribute('data-dragging', 'false');
    expect(target).toHaveAttribute('data-over', 'false');
    expect(live).toHaveTextContent('');
    expect(onDrop).not.toHaveBeenCalled();
  });

  it('leaves an element with nothing to carry undraggable', () => {
    renderBoard({ payload: null });
    expect(screen.getByTestId('source')).toHaveAttribute('draggable', 'false');
  });

  it('is off outside a provider, so a block rendered alone never drags', () => {
    render(<Source payload={SESSION} />);
    expect(screen.getByTestId('source')).toHaveAttribute('draggable', 'false');
  });
});

describe('PlanDragProvider copy (waits for the contremaitre bump)', () => {
  it('speaks the date under the pointer in the catalogue’s words', async () => {
    const { live } = renderBoard();
    const data = await startDrag();
    fireEvent.dragEnter(screen.getByTestId(`target-${OPEN_DATE}`), { dataTransfer: data });
    expect(live).toHaveTextContent('Drop here: Tuesday, December 1');
    fireEvent.dragEnter(screen.getByTestId(`target-${FULL_DATE}`), { dataTransfer: data });
    expect(live).toHaveTextContent('Not here: Wednesday, December 2 has passed or is full.');
  });
});
