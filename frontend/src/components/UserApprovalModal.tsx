// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useId, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { adminApi } from '../services/api';
import { confirmWithPasskey } from '../services/api/adminStepUp';
import type { User, UserManagementResponse } from '../types/api';
import { Button, Card, Textarea, Alert } from './ui';
import { Badge } from './ui/Badge';
import AdminActionError from './AdminActionError';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { ADMIN_LOCALE } from '../utils/adminLocale';
import { useDialog } from '../hooks/useDialog';
import { hasAdminRole } from '@pierre/shared-types';
import { adminTierLabel } from '../utils/adminTier';

interface UserApprovalModalProps {
  user: User | null;
  isOpen: boolean;
  onClose: () => void;
  action: 'approve' | 'suspend';
}

export default function UserApprovalModal({ 
  user, 
  isOpen, 
  onClose, 
  action 
}: UserApprovalModalProps) {
  const [reason, setReason] = useState('');
  const queryClient = useQueryClient();

  const approvalMutation = useMutation({
    mutationFn: async () => {
      if (!user) throw new Error('No user selected');
      
      if (action === 'approve') {
        return confirmWithPasskey({ action: 'reinstate_admin', user_id: user.id }, hasAdminRole(user), (passkey) =>
          adminApi.approveUser(user.id, reason || undefined, ...(passkey ? [passkey] : [])),
        );
      } else {
        return adminApi.suspendUser(user.id, reason || undefined);
      }
    },
    onSuccess: (response: UserManagementResponse) => {
      // Refresh user lists
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminUsers.pending() });
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminUsers.list() });
      
      // Show success message
      console.log(`User ${action}d successfully:`, response.message);
      
      // Close modal
      onClose();
      setReason('');
    },
    onError: (error) => {
      console.error(`Failed to ${action} user:`, error);
    }
  });

  const handleSubmit = () => {
    approvalMutation.mutate();
  };

  const handleClose = () => {
    onClose();
    setReason('');
    // The dialog stays mounted between accounts: a refusal about one must not
    // be read on the next one it opens for.
    approvalMutation.reset();
  };
  const titleId = useId();
  // Focus trap, focus restore, Escape and the scroll lock: one layer on the
  // same stack as every other dialog.
  const { containerRef } = useDialog({ open: isOpen && !!user, onClose: handleClose });

  if (!isOpen || !user) return null;

  const actionTitle = action === 'approve' ? 'Approve User' : 'Suspend User';
  const actionVerb = action === 'approve' ? 'approve' : 'suspend';

  return (
    <div
      ref={containerRef}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      className="fixed inset-0 bg-black/70 flex items-center justify-center z-50 focus:outline-none"
    >
      <div className="bg-surface-container-low rounded-lg max-w-md w-full m-4 border ghost-border">
        <div className="p-6">
          <div className="flex justify-between items-start mb-4">
            <h2 id={titleId} className="text-xl font-semibold text-on-surface">
              {actionTitle}
            </h2>
            <button
              onClick={handleClose}
              aria-label="Close modal"
              className="text-on-surface-variant hover:text-on-surface"
            >
              <svg className="w-6 h-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
              </svg>
            </button>
          </div>

          <Card variant="dark" className="mb-4 p-4 bg-surface-container-low">
            <div className="flex items-start justify-between">
              <div>
                <h3 className="font-medium text-on-surface">{user.display_name || 'Unnamed User'}</h3>
                <p className="text-sm text-on-surface-variant">{user.email}</p>
                <p className="text-sm text-outline mt-1">
                  Registered: {new Date(user.created_at).toLocaleDateString(ADMIN_LOCALE)}
                </p>
              </div>
              <div className="flex flex-col items-end space-y-1">
                <Badge
                  variant={
                    user.user_status === 'pending' ? 'warning' :
                    user.user_status === 'active' ? 'success' : 'destructive'
                  }
                  className="text-xs"
                >
                  {user.user_status}
                </Badge>
                <span className="text-xs text-on-surface-variant">{adminTierLabel(user.tier)}</span>
              </div>
            </div>
          </Card>

          <div className="mb-4">
            <Textarea
              id="reason"
              label={`Reason ${action === 'approve' ? '(optional)' : '(recommended)'}`}
              rows={3}
              placeholder={`Explain why you are ${action === 'approve' ? 'approving' : 'suspending'} this user...`}
              value={reason}
              onChange={(e) => setReason(e.target.value)}
            />
          </div>

          <div className="flex space-x-3">
            <Button
              variant="outline"
              onClick={handleClose}
              disabled={approvalMutation.isPending}
              className="flex-1"
            >
              Cancel
            </Button>
            <Button
              onClick={handleSubmit}
              disabled={approvalMutation.isPending}
              variant={action === 'approve' ? 'success' : 'danger'}
              className="flex-1"
            >
              {approvalMutation.isPending ? (
                <div className="flex items-center justify-center">
                  <div className="pierre-spinner w-4 h-4 mr-2 border-current border-t-transparent" />
                  {action === 'approve' ? 'Approving...' : 'Suspending...'}
                </div>
              ) : (
                `${actionVerb.charAt(0).toUpperCase()}${actionVerb.slice(1)} User`
              )}
            </Button>
          </div>

          {approvalMutation.isError && (
            <Alert tone="error" className="mt-3 border rounded-md">
              {/* The server's own sentence when it refused the request ("Cannot
                  suspend the last active admin"): only it knows why. */}
              <p role="alert">
                <AdminActionError
                  error={approvalMutation.error}
                  fallback={`Failed to ${actionVerb} user. Please try again.`}
                />
              </p>
            </Alert>
          )}
        </div>
      </div>
    </div>
  );
}