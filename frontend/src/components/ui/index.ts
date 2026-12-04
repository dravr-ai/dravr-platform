// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Central export file for all Pierre UI components
// ABOUTME: Provides consistent design system components across the application

// Core components
export { Button } from './Button';
export { IconButton } from './IconButton';
export { Card, CardHeader } from './Card';
export { Section } from './Section';
export type { SectionProps } from './Section';
export { EmptyState } from './EmptyState';
export type { EmptyStateProps, EmptyStateAction } from './EmptyState';
export { Badge } from './Badge';
export { BADGE_TONE } from './badgeTone';
export type { BadgeTone } from './badgeTone';
export { Alert } from './Alert';
export type { AlertProps } from './Alert';
export { ALERT_TONE } from './alertTone';
export type { AlertTone } from './alertTone';
export { Switch } from './Switch';
export type { SwitchProps } from './Switch';
export { StatusIndicator } from './StatusIndicator';
export { StatusFilter } from './StatusFilter';
export type { StatusFilterProps, StatusFilterValue } from './StatusFilter';
export { CountBadge, SegmentedControl } from './SegmentedControl';
export type { SegmentedControlProps, SegmentedOption } from './SegmentedControl';
export { Chip } from './Chip';
export type { ChipProps } from './Chip';

// Form components
export { Input } from './Input';
export { SearchField } from './SearchField';
export type { SearchFieldProps } from './SearchField';
export { RevealButton } from './RevealButton';
export type { RevealButtonProps } from './RevealButton';
export type { InputProps } from './Input';
export { Textarea } from './Textarea';
export type { TextareaProps } from './Textarea';
export { Checkbox, Radio } from './Checkbox';
export type { CheckboxProps, RadioProps } from './Checkbox';
export { Select } from './Select';
export type { SelectProps, SelectOption } from './Select';
export { Slider } from './Slider';
export type { SliderProps } from './Slider';
export { FilePickerButton } from './FilePickerButton';
export type { FilePickerButtonProps } from './FilePickerButton';

// Overlay components
export { Modal, ModalActions } from './Modal';
export type { ModalProps, ModalActionsProps } from './Modal';
export { ConfirmDialog } from './ConfirmDialog';
export type { ConfirmDialogProps, ConfirmDialogVariant } from './ConfirmDialog';

// Content display components

// Navigation components
export { TabHeader } from './TabHeader';
export type { TabHeaderProps } from './TabHeader';
export { Tabs, TabPanel } from './Tabs';
export type { TabsProps, TabPanelProps, Tab } from './Tabs';

// Feedback components
export { ToastProvider } from './Toast';
export { useToast, useSuccessToast, useErrorToast, useWarningToast, useInfoToast } from './useToast';
export type { Toast, ToastType } from './ToastContext';

// Progress components
export { CircularProgress } from './CircularProgress';
export type { CircularProgressProps } from './CircularProgress';

// Loading components
export {
  Skeleton,
  TextSkeleton,
  CardSkeleton,
  StatCardSkeleton,
  TableRowSkeleton,
  TableSkeleton,
  ChartSkeleton,
  AvatarSkeleton,
  ListSkeleton,
  ZoneEditorSkeleton,
} from './Skeleton';
export { Sheet } from './Sheet';
export type { SheetProps, SheetSide } from './Sheet';
export { OverflowMenu } from './OverflowMenu';
export type { OverflowMenuItem, OverflowMenuProps } from './OverflowMenu';
