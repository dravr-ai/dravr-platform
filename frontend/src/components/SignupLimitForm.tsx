// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One sign-up ceiling on Platform Settings: a whole-number field, its Save button and what it counts
// ABOUTME: Shared by the daily and the hourly limit; Save wakes only for a valid value that differs from the saved one

import type { FormEvent } from 'react';
import { Button, Input } from './ui';

interface SignupLimitFormProps {
  id: string;
  label: string;
  saveLabel: string;
  hint: string;
  /** The limit the server holds. */
  saved: number;
  /** The value being typed, or `null` while the field shows the saved one. */
  draft: string | null;
  onDraft: (value: string) => void;
  onSave: (limit: number) => void;
  pending: boolean;
}

export default function SignupLimitForm({
  id,
  label,
  saveLabel,
  hint,
  saved,
  draft,
  onDraft,
  onSave,
  pending,
}: SignupLimitFormProps) {
  const value = draft ?? String(saved);
  const parsed = /^\d+$/.test(value.trim()) ? Number(value.trim()) : null;
  const dirty = parsed !== saved;

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    if (parsed !== null && dirty) onSave(parsed);
  };

  return (
    <form onSubmit={handleSubmit} className="p-4 bg-surface-container-low rounded-lg border ghost-border">
      <div className="flex items-end gap-3">
        <div className="w-40">
          <Input
            id={id}
            type="number"
            min={0}
            step={1}
            inputMode="numeric"
            label={label}
            value={value}
            onChange={(e) => onDraft(e.target.value)}
            error={parsed === null ? 'Enter a whole number, 0 or more.' : undefined}
            disabled={pending}
            variant="dark"
          />
        </div>
        <Button type="submit" variant="secondary" disabled={parsed === null || !dirty || pending}>
          {saveLabel}
        </Button>
      </div>
      <p className="text-xs text-on-surface-variant mt-2">{hint}</p>
    </form>
  );
}
