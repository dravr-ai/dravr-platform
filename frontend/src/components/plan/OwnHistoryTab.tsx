// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Historique » of the Plan panel — what changed in the athlete's own plan, and who changed it: « Toi » or their agent by its name
// ABOUTME: Drawn through the workspace's PlanHistoryList, a page at a time, newest first (carnet#1843)

import { useTranslation } from '@pierre/i18n';
import { PLAN_SELF_KEYS, ownPlanHistoryLine } from '@pierre/ui-logic';
import { useOwnPlanHistory } from '../../hooks/useOwnPlan';
import { PlanHistoryList } from '../coach-home/workspace/PlanHistoryList';

export function OwnHistoryTab({ agentName }: { agentName: string }) {
  const { t, language } = useTranslation();
  const history = useOwnPlanHistory();
  return (
    <PlanHistoryList
      history={history}
      lineOf={(event) => ownPlanHistoryLine(event, { t, language, agentName })}
      intro={t(PLAN_SELF_KEYS.history.intro)}
      testIdPrefix="plan"
    />
  );
}
