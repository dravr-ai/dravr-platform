// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Boreal Checkbox and Radio — the choice controls that sit beside the editorial fields (DESIGN.md "Inputs / Fields")
// ABOUTME: Label + description sit beside the control, sharing Input's help/error voice

import React, { forwardRef, useId } from 'react';

// Input, Textarea and Select cover text entry; until these existed, every
// checkbox and radio in the app was hand-rolled, which is the same hole that
// let a boxed textarea sit beside an editorial underline for months.
// The edge is the only thing that shows an empty box is there, so it takes
// the outline token, which clears WCAG 1.4.11's 3:1 on every surface tier in
// both schemes; a ghost border does not.
const CONTROL =
  'w-4 h-4 shrink-0 border border-outline bg-surface-container-low text-primary ' +
  'focus:ring-2 focus:ring-primary focus:ring-offset-0 disabled:opacity-50 disabled:cursor-not-allowed';

interface ChoiceProps {
  /**
   * What the control chooses. Usually a string; a row that names an agent
   * passes its title, source line and reason so the whole row is the label
   * and one tap anywhere on it toggles the control.
   */
  label: React.ReactNode;
  /**
   * The label's ink. Defaults to the body ink; a control sitting on a tinted
   * hue passes that hue's `on-*-container` ink (DESIGN.md "The Bound Ink Rule").
   */
  labelClassName?: string;
  /** Secondary line under the label, in the same voice as Input's helpText. */
  description?: string;
  error?: string;
}

export interface CheckboxProps
  extends Omit<React.InputHTMLAttributes<HTMLInputElement>, 'type' | 'size'>,
    ChoiceProps {
  /**
   * Keeps the description out of the box's accessible name: the box is named
   * by its label alone (`aria-labelledby`) and described by the description,
   * which takes this id (`aria-describedby`). The description stays inside
   * the label, so a tap on it still toggles the box. Without it the label
   * element names the box, and its name runs on into the description.
   */
  descriptionId?: string;
  /** The description's size and ink, when it is more than a caption. Defaults to the caption voice. */
  descriptionClassName?: string;
}

const DESCRIPTION_VOICE = 'text-xs text-outline mt-0.5';

export const Checkbox = forwardRef<HTMLInputElement, CheckboxProps>(
  (
    {
      label,
      labelClassName = 'text-on-surface',
      description,
      descriptionId,
      descriptionClassName = DESCRIPTION_VOICE,
      error,
      className = '',
      id,
      disabled,
      ...props
    },
    ref,
  ) => {
    const reactId = useId();
    const inputId = id || reactId;
    const labelId = descriptionId ? `${inputId}-label` : undefined;

    return (
      <div className="w-full">
        <label
          htmlFor={inputId}
          className={`flex items-start gap-3 ${disabled ? 'cursor-not-allowed' : 'cursor-pointer'}`}
        >
          <input
            ref={ref}
            id={inputId}
            type="checkbox"
            disabled={disabled}
            aria-invalid={error ? true : undefined}
            aria-labelledby={labelId}
            aria-describedby={descriptionId && description ? descriptionId : undefined}
            className={`${CONTROL} rounded mt-0.5 ${className}`}
            {...props}
          />
          <span className="min-w-0">
            <span id={labelId} className={`block text-sm ${labelClassName}`}>
              {label}
            </span>
            {description && (
              <span id={descriptionId} className={`block ${descriptionClassName}`}>
                {description}
              </span>
            )}
          </span>
        </label>
        {error && <p className="mt-1.5 text-xs text-error">{error}</p>}
      </div>
    );
  }
);

Checkbox.displayName = 'Checkbox';

export interface RadioProps
  extends Omit<React.InputHTMLAttributes<HTMLInputElement>, 'type' | 'size'>,
    ChoiceProps {}

export const Radio = forwardRef<HTMLInputElement, RadioProps>(
  ({ label, labelClassName = 'text-on-surface', description, error, className = '', id, disabled, ...props }, ref) => {
    const reactId = useId();
    const inputId = id || reactId;

    return (
      <div className="w-full">
        <label
          htmlFor={inputId}
          className={`flex items-start gap-3 ${disabled ? 'cursor-not-allowed' : 'cursor-pointer'}`}
        >
          <input
            ref={ref}
            id={inputId}
            type="radio"
            disabled={disabled}
            aria-invalid={error ? true : undefined}
            className={`${CONTROL} rounded-full mt-0.5 ${className}`}
            {...props}
          />
          <span className="min-w-0">
            <span className={`block text-sm ${labelClassName}`}>{label}</span>
            {description && (
              <span className="block text-xs text-outline mt-0.5">{description}</span>
            )}
          </span>
        </label>
        {error && <p className="mt-1.5 text-xs text-error">{error}</p>}
      </div>
    );
  }
);

Radio.displayName = 'Radio';
