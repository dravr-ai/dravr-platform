// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the anchor form as a coach sees it — the athlete's own kind is not offered, nothing is preselected
// ABOUTME: The athlete's side of the same form is covered with the Settings pane in PhysiologySettings.test.tsx

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import type { OfferedFamily, SportPhysiology } from '@pierre/shared-types';
import { UnitsContext } from '@pierre/ui-logic';
import { i18n } from '@pierre/i18n';
import PhysiologyAnchorEditor from '../PhysiologyAnchorEditor';

const OFFERED: OfferedFamily[] = [{ sport: 'ride', anchors: [{ anchor: 'ftp', unit: 'watts' }] }];

function editor(ownAnchors?: SportPhysiology[]) {
  return render(
    <UnitsContext.Provider value="metric">
      <PhysiologyAnchorEditor
        target={{ mode: 'add' }}
        offered={OFFERED}
        onClose={vi.fn()}
        onSave={vi.fn()}
        inline
        ownAnchors={ownAnchors}
      />
    </UnitsContext.Provider>,
  );
}

describe('PhysiologyAnchorEditor kinds', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
  });

  it('offers a coach measured and estimated only, with no kind chosen for them and the method asked', () => {
    editor();
    const kind = within(screen.getByTestId('physiology-editor')).getByTestId('physiology-editor-kind');
    expect(kind).toHaveValue('');
    expect(within(kind).getAllByRole('option').map((option) => option.getAttribute('value'))).not.toContain('stated');
    expect(screen.getByTestId('physiology-editor-method')).toBeInTheDocument();
    expect(screen.getByTestId('physiology-editor-save')).toBeDisabled();
  });

  it("offers the athlete's own editor the stated kind", () => {
    editor([]);
    const kind = screen.getByTestId('physiology-editor-kind');
    expect(within(kind).getAllByRole('option').map((option) => option.getAttribute('value'))).toContain('stated');
  });
});
