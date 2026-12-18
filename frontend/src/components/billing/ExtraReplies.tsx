// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The billing page's extra-replies group — where they stand, the opt-in and the monthly cap, and what the window used
// ABOUTME: Drives GET/PUT /api/billing/extra-replies; a coach seat sells them with no opt-in and only sets its cap

import { useId, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import type { ExtraRepliesState, ExtraRepliesView } from '@pierre/shared-types';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { formatDate, formatMinorCurrency } from '@pierre/chat-utils';
import { refusalReason } from '@pierre/ui-logic';
import { billingApi } from '../../services/api';
import { Button, Input, Section, Switch } from '../ui';
import { parseExtraRepliesCap } from './extraRepliesCap';

/** The dot beside each state's word (DESIGN.md "Status"): a feedback tone, or the neutral edge for off. */
const STATE_DOT: Record<Exclude<ExtraRepliesState, 'unavailable'>, string> = {
  off: 'bg-outline-variant',
  opening: 'bg-info',
  live: 'bg-success',
  held: 'bg-warning',
  closing: 'bg-info',
};

/** The `details.reason` values a refused `PUT` names that the card has a sentence for. */
const REFUSAL_REASONS: ReadonlySet<string> = new Set([
  'billing_closed',
  'no_plan',
  'plan_ended',
  'plan_sells_none',
  'tier_overridden',
  'cohort',
]);

interface ExtraRepliesProps {
  /** The currency the page shows prices in, lowercase ISO 4217. */
  currency: string | undefined;
}

/** The extra-replies card (carnet#1062). Shown to an active account only: the route serves no other. */
export function ExtraReplies({ currency }: ExtraRepliesProps) {
  const { t } = useTranslation();
  const query = useQuery({
    queryKey: QUERY_KEYS.billing.extraReplies(),
    queryFn: () => billingApi.getExtraReplies(),
  });
  const view = query.data;
  // Here rather than in the form: a save that lands remounts the form on the server's new answer.
  const [saved, setSaved] = useState(false);

  // A group on the page, not a box: DESIGN.md "Cards / Containers".
  return (
    <Section title={t('billing.extras.title')} data-testid="extra-replies">
      {query.isLoading ? (
        <div className="animate-pulse h-4 bg-surface-container-high rounded w-1/2" />
      ) : view ? (
        // Keyed on what the server holds, so a save that lands starts the form again from it.
        <ExtraRepliesBody
          key={`${view.enabled}:${view.monthly_cap}`}
          view={view}
          currency={currency}
          saved={saved}
          onSaved={setSaved}
        />
      ) : (
        <p className="text-sm text-on-surface-variant">{t('billing.extras.loadFailed')}</p>
      )}
    </Section>
  );
}

function ExtraRepliesBody({
  view,
  currency,
  saved,
  onSaved,
}: {
  view: ExtraRepliesView;
  currency: string | undefined;
  /** The last save landed, and nothing was changed since. */
  saved: boolean;
  onSaved: (saved: boolean) => void;
}) {
  const { t, language } = useTranslation();
  const queryClient = useQueryClient();
  const capId = useId();
  const switchLabelId = useId();
  const [enabled, setEnabled] = useState(view.automatic || view.enabled);
  const [capText, setCapText] = useState(view.monthly_cap == null ? '' : String(view.monthly_cap));
  const [invalid, setInvalid] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const save = useMutation({
    mutationFn: (choice: { enabled: boolean; monthly_cap: number | null }) => billingApi.setExtraReplies(choice),
    onMutate: () => {
      onSaved(false);
      setSaveError(null);
    },
    onSuccess: () => {
      onSaved(true);
      // Read again rather than seed the cache: a PUT answer's price can be null.
      return queryClient.invalidateQueries({ queryKey: QUERY_KEYS.billing.extraReplies() });
    },
    onError: (refusal) => {
      const reason = refusalReason(refusal);
      setSaveError(
        reason !== undefined && REFUSAL_REASONS.has(reason)
          ? t(`billing.extras.unavailable.${reason}`)
          : t('billing.extras.saveFailed'),
      );
    },
  });

  const unavailable =
    view.state === 'unavailable' ? (
      <p className="text-sm text-on-surface-variant" data-testid="extra-replies-unavailable">
        {view.unavailable_reason
          ? t(`billing.extras.unavailable.${view.unavailable_reason}`)
          : t('billing.extras.unavailable.plan_sells_none')}
      </p>
    ) : null;
  // A payer who opted in keeps the form while none are sold: the server
  // always takes an opt-out, and only a new choice asks the provider again
  // after it refused for want of a payment method.
  if (view.state === 'unavailable' && !view.enabled) {
    return unavailable;
  }

  const unitPrice = currency != null ? view.unit_price?.[currency] : undefined;
  const intro = unitPrice != null && currency != null
    ? t('billing.extras.intro', { amount: formatMinorCurrency(unitPrice, currency, language) })
    : t('billing.extras.introNoPrice');

  const submit = () => {
    const cap = parseExtraRepliesCap(capText);
    // Opting out keeps the cap the server holds: only an opt-in, or a coach seat's cap, is checked.
    const checked = enabled || view.automatic;
    if (checked && (cap === undefined || (cap === null && view.cap_required))) {
      setInvalid(true);
      return;
    }
    setInvalid(false);
    save.mutate({
      enabled: checked,
      monthly_cap: checked ? (cap ?? null) : (cap ?? view.monthly_cap),
    });
  };

  return (
    <div className="space-y-4">
      <p className="text-sm text-on-surface-variant">{intro}</p>
      {view.state === 'unavailable' ? (
        unavailable
      ) : (
        <div className="flex items-center gap-2 text-sm text-on-surface" data-testid="extra-replies-state">
          <span aria-hidden="true" className={`inline-block h-2 w-2 rounded-full ${STATE_DOT[view.state]}`} />
          <span>{t(`billing.extras.state.${view.state}`)}</span>
        </div>
      )}
      {view.automatic && <p className="text-sm text-on-surface-variant">{t('billing.extras.automatic')}</p>}
      {view.used != null && view.resets_at != null && (
        <p className="text-sm text-on-surface-variant" data-testid="extra-replies-usage">
          {view.monthly_cap != null
            ? t('billing.extras.usage', {
                used: view.used,
                cap: view.monthly_cap,
                date: formatDate(view.resets_at, language),
              })
            : // A coach seat's automatic extras carry no cap of the athlete's own.
              t('billing.extras.usageNoCap', { used: view.used, date: formatDate(view.resets_at, language) })}
        </p>
      )}
      <div className="flex items-center gap-3">
        <Switch
          checked={enabled}
          onChange={(next) => {
            setEnabled(next);
            onSaved(false);
          }}
          aria-labelledby={switchLabelId}
          disabled={view.automatic || save.isPending}
          data-testid="extra-replies-toggle"
        />
        <span id={switchLabelId} className="text-sm font-medium text-on-surface">
          {t('billing.extras.toggle')}
        </span>
      </div>
      <div className="flex flex-wrap items-start gap-4">
        <div className="w-48">
          <Input
            id={capId}
            label={t('billing.extras.capLabel')}
            inputMode="numeric"
            value={capText}
            placeholder={view.automatic ? t('billing.extras.noCap') : undefined}
            onChange={(event) => {
              setCapText(event.target.value);
              setInvalid(false);
              onSaved(false);
            }}
            disabled={save.isPending}
            error={invalid ? t('billing.extras.capInvalid') : undefined}
            helpText={t('billing.extras.capHint')}
            data-testid="extra-replies-cap"
          />
        </div>
        <Button onClick={submit} disabled={save.isPending} className="mt-7">
          {save.isPending ? t('billing.extras.saving') : t('billing.extras.save')}
        </Button>
      </div>
      {saved && (
        <p role="status" className="text-sm text-on-surface-variant">{t('billing.extras.saved')}</p>
      )}
      {saveError && (
        <p role="alert" className="text-sm text-error">{saveError}</p>
      )}
    </div>
  );
}
