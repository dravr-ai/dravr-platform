// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The icon of one piece of feedback on the admin Feedback screen: a thumb up, a thumb down or a message
// ABOUTME: Decorative: whoever draws it also says the kind in words (`kindLabel`)

import { MessageSquare, ThumbsDown, ThumbsUp } from 'lucide-react';
import type { AdminFeedbackItem } from '@pierre/shared-types';

export function FeedbackKindIcon({ rating }: Pick<AdminFeedbackItem, 'rating'>) {
  const Icon = rating === null ? MessageSquare : rating === 'up' ? ThumbsUp : ThumbsDown;
  return <Icon className="h-4 w-4" aria-hidden="true" />;
}
