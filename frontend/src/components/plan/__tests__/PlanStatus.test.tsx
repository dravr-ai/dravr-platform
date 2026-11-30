// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Plan tab's status pattern — an 8px dot in the tone's feedback colour, then its word, never a tinted chip or coloured text
// ABOUTME: Pins each tone's dot, the hidden dot, and that a given label becomes what a screen reader hears instead of the word (carnet#1843)

import { describe, it, expect } from 'vitest';
import { render, screen } from '@testing-library/react';
import { PlanStatus, type PlanStatusTone } from '../PlanStatus';

function dotOf(container: HTMLElement): HTMLElement {
  const dot = container.querySelector<HTMLElement>('[data-plan-status-dot]');
  if (dot === null) throw new Error('no status dot');
  return dot;
}

describe('PlanStatus', () => {
  it('draws an 8px dot the screen reader skips, then the word', () => {
    const { container } = render(<PlanStatus tone="proposed" word="Proposed" testId="status" />);
    const status = screen.getByTestId('status');
    expect(status).toHaveTextContent('Proposed');
    expect(status).toHaveAttribute('data-tone', 'proposed');
    const dot = dotOf(container);
    expect(dot).toHaveAttribute('aria-hidden', 'true');
    expect(dot).toHaveClass('h-2', 'w-2', 'rounded-full');
    // The word keeps the context's ink: a status is never red or green text.
    expect(screen.getByText('Proposed').className).not.toMatch(/text-(success|error|warning|info)/);
  });

  it.each<[PlanStatusTone, string[]]>([
    ['proposed', ['bg-info']],
    ['waiting', ['bg-warning']],
    ['upToDate', ['bg-success']],
    ['done', ['bg-success']],
    ['missed', ['bg-error']],
    ['planned', ['border-outline']],
    ['offPlan', ['border-success']],
    ['added', ['bg-warning']],
    ['edited', ['bg-warning']],
  ])('gives %s its feedback tone', (tone, classes) => {
    const { container } = render(<PlanStatus tone={tone} word="word" />);
    expect(dotOf(container)).toHaveClass(...classes);
  });

  it('never tints the status as a chip', () => {
    render(<PlanStatus tone="waiting" word="Intervals.icu has 2 changes waiting" testId="status" />);
    const status = screen.getByTestId('status');
    expect(status.className).not.toMatch(/\bbg-|rounded-full|px-/);
  });

  it('reads the word itself when no label is given', () => {
    render(
      <button type="button">
        <PlanStatus tone="upToDate" word="Up to date" />
      </button>,
    );
    expect(screen.getByRole('button', { name: 'Up to date' })).toBeInTheDocument();
  });

  it('makes a given label what the screen reader hears instead of the word', () => {
    render(
      <button type="button">
        <PlanStatus tone="upToDate" word="Up to date" label="Intervals.icu is up to date" />
      </button>,
    );
    expect(screen.getByRole('button', { name: 'Intervals.icu is up to date' })).toBeInTheDocument();
    expect(screen.getByText('Up to date')).toHaveAttribute('aria-hidden', 'true');
    expect(screen.getByText('Intervals.icu is up to date')).toHaveClass('sr-only');
  });

  it('cuts a long word with an ellipsis by default, and wraps it on request beside a first-line dot', () => {
    const { container, rerender } = render(<PlanStatus tone="missed" word="Not done" />);
    expect(screen.getByText('Not done')).toHaveClass('truncate');
    rerender(<PlanStatus tone="missed" word="Not done" wrap />);
    const word = screen.getByText('Not done');
    expect(word).not.toHaveClass('truncate');
    expect(word).toHaveClass('whitespace-normal', 'break-words');
    expect(dotOf(container)).toHaveClass('mt-1');
  });

  it('takes its type size from the context it sits in', () => {
    render(<PlanStatus tone="done" word="Done · 82 min" className="text-xs text-on-surface-variant" testId="status" />);
    expect(screen.getByTestId('status')).toHaveClass('inline-flex', 'text-xs', 'text-on-surface-variant');
  });
});
