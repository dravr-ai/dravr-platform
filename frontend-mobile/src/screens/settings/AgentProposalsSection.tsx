// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Connected apps' "Proposed records" — what outside apps proposed, grouped by app and labelled field by field
// ABOUTME: Confirm or Reject each record or all of one app's; nothing an app proposes is used until confirmed (carnet#1544)

import React from 'react';
import { ActivityIndicator, Alert, Text, View } from 'react-native';
import type { AgentProposal } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import {
  AGENT_PROPOSALS_KEYS,
  agentFieldLabel,
  agentFieldValue,
  agentStreamLabelKey,
  describeApiError,
  groupByApp,
  type AgentDecision,
} from '@pierre/ui-logic';
import { formatDate } from '@pierre/chat-utils';
import { useThemeColors } from '../../constants/theme';
import { EmptyState, Row, Section } from '../../components/ui';
import { useAgentDecision, useAgentProposals } from '../../hooks/useAgentProposals';

/** A record's fields, each by its label. */
function fieldsLine(record: AgentProposal, t: (key: string) => string): string {
  return Object.entries(record.fields)
    .map(([field, value]) => `${agentFieldLabel(field, t)}: ${agentFieldValue(value)}`)
    .join(' · ');
}

/** The athlete's pending proposals, each app's under its name, with its own Confirm all and Reject all. */
export function AgentProposalsSection(): React.JSX.Element {
  const { t, language } = useTranslation();
  const colors = useThemeColors();
  const { data, isLoading, isError, error } = useAgentProposals('pending');
  const decision = useAgentDecision();
  const records = data ?? [];

  const decide = (answer: AgentDecision): void =>
    decision.mutate(answer, {
      onError: (err: unknown) => {
        Alert.alert(t(AGENT_PROPOSALS_KEYS.failed), describeApiError(err, { t, fallbackKey: 'errors.unknown' }));
      },
    });

  const action = (label: string, testID: string, onPress: () => void, describedBy?: string): React.JSX.Element => (
    <Text
      className="text-sm font-medium text-primary"
      accessibilityRole="button"
      accessibilityLabel={describedBy ? `${label}: ${describedBy}` : label}
      accessibilityState={{ disabled: decision.isPending }}
      disabled={decision.isPending}
      onPress={onPress}
      testID={testID}
    >
      {label}
    </Text>
  );

  return (
    <Section title={t(AGENT_PROPOSALS_KEYS.title)} testID="agent-proposals">
      {isLoading ? (
        <View className="items-center py-4">
          <ActivityIndicator color={colors.text.primary} />
        </View>
      ) : isError ? (
        <Text className="text-sm text-error px-4 py-3" testID="agent-proposals-error">
          {describeApiError(error, { t, fallbackKey: AGENT_PROPOSALS_KEYS.failed })}
        </Text>
      ) : records.length === 0 ? (
        <EmptyState testID="agent-proposals-empty">{t(AGENT_PROPOSALS_KEYS.empty)}</EmptyState>
      ) : (
        groupByApp(records).map((group) => {
          const ids = group.records.map((record) => record.id);
          return (
            <View key={group.clientId} testID={`agent-proposals-app-${group.clientId}`}>
              <Row
                title={t(AGENT_PROPOSALS_KEYS.proposedBy, { name: group.name })}
                subtitle={group.grantLive ? undefined : t(AGENT_PROPOSALS_KEYS.revokedHint)}
                trailing={
                  <View className="flex-row gap-4">
                    {action(
                      t(AGENT_PROPOSALS_KEYS.confirmAll, { name: group.name }),
                      `agent-proposals-confirm-all-${group.clientId}`,
                      () => decide({ ids, decision: 'confirm' }),
                    )}
                    {action(
                      t(AGENT_PROPOSALS_KEYS.rejectAll, { name: group.name }),
                      `agent-proposals-reject-all-${group.clientId}`,
                      () => decide({ ids, decision: 'reject' }),
                    )}
                  </View>
                }
              />
              {group.records.map((record, index) => {
                const stream = t(agentStreamLabelKey(record.stream));
                return (
                  <Row
                    key={record.id}
                    testID={`agent-proposal-${record.id}`}
                    title={stream}
                    subtitle={[fieldsLine(record, t), formatDate(record.createdAt, language)].join(' · ')}
                    last={index === group.records.length - 1}
                    trailing={
                      <View className="flex-row gap-4">
                        {action(
                          t(AGENT_PROPOSALS_KEYS.confirm),
                          `agent-proposal-confirm-${record.id}`,
                          () => decide({ ids: [record.id], decision: 'confirm' }),
                          stream,
                        )}
                        {action(
                          t(AGENT_PROPOSALS_KEYS.reject),
                          `agent-proposal-reject-${record.id}`,
                          () => decide({ ids: [record.id], decision: 'reject' }),
                          stream,
                        )}
                      </View>
                    }
                  />
                );
              })}
            </View>
          );
        })
      )}
    </Section>
  );
}
