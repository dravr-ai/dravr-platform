// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One session of a calendar date — a button opening its editor, its sport, title, length and marks — for the coach's workspace and the athlete's own Plan tab
// ABOUTME: Only a convention or outside-evidence session carries the diamond; the coach's call and the editor's marks are the coach's variant's (carnet#1816, #1843)

import { useId } from 'react';
import { Check, Diamond, Eye, Pencil } from 'lucide-react';
import { clsx } from 'clsx';
import { useTranslation, type TFunction } from '@pierre/i18n';
import type { PlanDay } from '@pierre/shared-types';
import { COACH_CALL_KEYS, evidenceCallReason, evidenceChipLabel, outsideEvidenceLabel } from '@pierre/chat-utils';
import { PLAN_WORKSPACE_KEYS, ROW_DATE, SESSION_EDITOR_KEYS, formatCivilDate, sportLabel } from '@pierre/ui-logic';
import { BADGE_TONE } from '../../ui';
import type { SessionEditorOpening } from '../../chat/SessionEditorSheet';

/**
 * Whose calendar the block sits on. The coach's carries the editor's
 * « Ajoutée » / « Modifiée » badge and the coach's call; the athlete's own
 * draws its marks beside the block, and their call — theirs, not a coach's —
 * leaves the evidence mark standing.
 */
export type CalendarVariant = 'coach' | 'own';

/** How a caller draws one session over the defaults: its name, a past session read only, a session a proposal holds. */
export interface SessionView {
  /** The button's name, in place of « Modifier {session}, {date} ». */
  label?: string;
  /** The session opens to be read only: an eye where the pencil is. */
  readOnly?: boolean;
  /** The session cannot be opened until its date's proposal is answered: it is drawn as text, and this says why. */
  locked?: string;
}

/** A session's one mark: the coach's call, or the diamond with where its evidence sits. */
type SessionMark = { kind: 'call'; text: string } | { kind: 'evidence'; text: string };

/**
 * The mark a session carries, if any: the coach's call when they kept it
 * (`calls`), else the diamond on a session resting on convention or outside
 * its family's evidence. A rest day and every other session carry none.
 */
function sessionMark(day: PlanDay, calls: boolean, t: TFunction): SessionMark | null {
  if (day.rest) return null;
  if (calls && day.coach_call === true) return { kind: 'call', text: t(COACH_CALL_KEYS.badge) };
  const reason = evidenceCallReason(day);
  const text =
    reason === 'outside'
      ? outsideEvidenceLabel(day, t)
      : reason === 'convention' && day.evidence
        ? evidenceChipLabel(day.evidence, t)
        : undefined;
  return text === undefined ? null : { kind: 'evidence', text };
}

interface WorkspaceSessionBlockProps {
  day: PlanDay;
  position: number;
  entries: PlanDay[];
  past: boolean;
  /** The id the session's title carries, which the controls beside it are described by. */
  titleId: string;
  /** The session's button, which takes focus once a control under it is gone. */
  buttonRef: (node: HTMLButtonElement | null) => void;
  onEdit: (opening: SessionEditorOpening) => void;
  variant: CalendarVariant;
  view?: SessionView;
}

/** One session of a date: a button opening its editor (or plain text while a proposal holds it), its sport, title, length and marks. */
export function WorkspaceSessionBlock({
  day,
  position,
  entries,
  past,
  titleId,
  buttonRef,
  onEdit,
  variant,
  view,
}: WorkspaceSessionBlockProps) {
  const { t, language } = useTranslation();
  const partId = useId();
  const title = day.rest ? t('chat.restDay') : day.workout;
  const meta = [
    day.duration_min !== undefined ? t('plan.editor.minutes', { count: day.duration_min }) : null,
    day.intensity,
  ].filter((part): part is string => typeof part === 'string' && part.length > 0);
  const badge =
    variant !== 'coach'
      ? null
      : day.added
        ? t(SESSION_EDITOR_KEYS.added)
        : day.edited
          ? t(SESSION_EDITOR_KEYS.edited)
          : null;
  const mark = sessionMark(day, variant === 'coach', t);
  const showsMeta = meta.length > 0 && !day.rest;
  // The button's name is the session and its date; what else the block
  // shows — its sport and length, the editor's mark, its evidence — is its
  // description.
  const described = [
    !day.rest && `${partId}-sport`,
    showsMeta && `${partId}-meta`,
    badge !== null && `${partId}-badge`,
    mark !== null && `${partId}-mark`,
  ]
    .filter((id): id is string => typeof id === 'string')
    .join(' ');
  const locked = view?.locked;
  const Icon = view?.readOnly ? Eye : Pencil;

  const body = (
    <>
      <span className="flex w-full items-center justify-between gap-1">
        <span id={`${partId}-sport`} className="truncate text-xs text-on-surface-variant">
          {day.rest ? '' : sportLabel(t, day.sport)}
        </span>
        {locked === undefined && <Icon className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />}
      </span>
      <span
        id={titleId}
        className={clsx(
          'min-w-0 break-words text-sm font-medium leading-snug lg:hyphens-auto xl:hyphens-manual',
          past || day.rest ? 'text-on-surface-variant' : 'text-on-surface',
        )}
      >
        {title}
      </span>
      {showsMeta && (
        <span id={`${partId}-meta`} className="text-xs text-on-surface-variant">
          {meta.join(' · ')}
        </span>
      )}
      {badge !== null && (
        <span
          id={`${partId}-badge`}
          className={`${BADGE_TONE.neutral.tone} self-start rounded-full px-1.5 text-xs font-medium`}
        >
          {badge}
        </span>
      )}
      {mark !== null && (
        <span
          id={`${partId}-mark`}
          className="flex min-w-0 items-start gap-1 text-xs text-on-surface-variant"
          data-testid={mark.kind === 'call' ? 'workspace-session-coach-call' : 'workspace-session-evidence'}
        >
          {mark.kind === 'call' ? (
            <Check className="mt-0.5 h-3 w-3 shrink-0" aria-hidden="true" />
          ) : (
            <Diamond className="mt-0.5 h-3 w-3 shrink-0" aria-hidden="true" />
          )}
          {/* A column narrower than the mark's longest word hyphenates it rather than overflow the cell. */}
          <span className="min-w-0 hyphens-auto break-words">{mark.text}</span>
        </span>
      )}
    </>
  );

  // A session its date's proposal holds is read, not opened: the answers to
  // the proposal sit under the date, and this says so to a screen reader.
  if (locked !== undefined) {
    return (
      <div
        data-testid={`workspace-session-${day.date}-${position}`}
        data-locked="true"
        className="flex w-full flex-col gap-0.5 rounded-md p-1.5 text-left lg:p-1 xl:p-1.5"
      >
        {body}
        <span className="sr-only">{locked}</span>
      </div>
    );
  }

  return (
    <button
      type="button"
      ref={buttonRef}
      aria-haspopup="dialog"
      aria-label={
        view?.label ??
        t(PLAN_WORKSPACE_KEYS.editSession, { session: title, date: formatCivilDate(day.date, language, ROW_DATE) })
      }
      aria-describedby={described || undefined}
      onClick={() => onEdit({ day, entries, mode: 'edit' })}
      data-testid={`workspace-session-${day.date}-${position}`}
      className="flex w-full flex-col gap-0.5 rounded-md p-1.5 text-left transition-colors hover:bg-surface-container-low focus-ring lg:p-1 xl:p-1.5"
    >
      {body}
    </button>
  );
}
