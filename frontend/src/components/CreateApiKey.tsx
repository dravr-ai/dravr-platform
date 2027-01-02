// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import React, { useState } from 'react';
import { useMutation } from '@tanstack/react-query';
import { adminApi } from '../services/api';
import { confirmWithPasskey } from '../services/api/adminStepUp';
import type { AdminPermission, CreateAdminTokenResponse } from '../types/api';
import { BADGE_TONE, Textarea, Input, ALERT_TONE } from './ui';
import AdminActionError from './AdminActionError';

/** The longest a super-admin token lives, in days; the server refuses more, and none at all. */
const SUPER_ADMIN_MAX_DAYS = 365;

/** What the form asks for a token with. */
interface TokenRequest {
  service_name: string;
  service_description?: string;
  permissions?: string[];
  is_super_admin: boolean;
  expires_in_days?: number;
}

/** Mint the token, with the admin's passkey when the server asks for it. */
function createToken({ is_super_admin, ...named }: TokenRequest): Promise<CreateAdminTokenResponse> {
  return confirmWithPasskey({ action: 'create_token', ...named }, is_super_admin, (passkey) =>
    adminApi.createAdminToken({ ...named, is_super_admin, ...(passkey && { passkey }) }),
  );
}

interface CreateApiKeyProps {
  onBack: () => void;
  onTokenCreated: (response: CreateAdminTokenResponse) => void;
}

const PERMISSION_DESCRIPTIONS: Record<AdminPermission, { label: string; description: string; danger?: boolean }> = {
  provision_keys: {
    label: 'Provision API Keys',
    description: 'Create new API keys for users and applications',
  },
  list_keys: {
    label: 'List API Keys',
    description: 'View and list existing API keys',
  },
  revoke_keys: {
    label: 'Revoke API Keys',
    description: 'Revoke existing API keys',
    danger: true,
  },
  update_key_limits: {
    label: 'Update Key Limits',
    description: 'Change the rate limits of existing API keys',
  },
  manage_users: {
    label: 'Manage Users',
    description: 'Approve, suspend and pre-approve users, and reset their passwords',
    danger: true,
  },
  manage_admin_tokens: {
    label: 'Manage Admin Tokens',
    description: 'Create, rotate and revoke admin tokens that are not super-admin',
    danger: true,
  },
  view_audit_logs: {
    label: 'View Audit Logs',
    description: 'Access audit logs and activity history',
  },
  view_configuration: {
    label: 'View Configuration',
    description: 'Read server configuration and the tool catalogue',
  },
  manage_configuration: {
    label: 'Manage Configuration',
    description: 'Change server configuration, prompts and guardrails',
    danger: true,
  },
  manage_website: {
    label: 'Manage Website',
    description: 'Send dravr.ai docs sign-in links and redeem them',
  },
};

export default function CreateApiKey({ onBack, onTokenCreated }: CreateApiKeyProps) {
  const [serviceName, setServiceName] = useState('');
  const [serviceDescription, setServiceDescription] = useState('');
  const [selectedPermissions, setSelectedPermissions] = useState<Set<AdminPermission>>(new Set(['provision_keys']));
  const [isSuperAdmin, setIsSuperAdmin] = useState(false);
  const [expiresInDays, setExpiresInDays] = useState<number | null>(365);
  const [neverExpires, setNeverExpires] = useState(false);

  const createTokenMutation = useMutation({
    mutationFn: createToken,
    onSuccess: (response) => {
      onTokenCreated(response);
    },
  });

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    
    if (!serviceName.trim()) {
      return;
    }

    const tokenData = {
      service_name: serviceName.trim(),
      service_description: serviceDescription.trim() || undefined,
      permissions: isSuperAdmin ? undefined : Array.from(selectedPermissions),
      is_super_admin: isSuperAdmin,
      expires_in_days: neverExpires ? 0 : expiresInDays || undefined,
    };

    createTokenMutation.mutate(tokenData);
  };

  const handlePermissionToggle = (permission: AdminPermission) => {
    const newPermissions = new Set(selectedPermissions);
    if (newPermissions.has(permission)) {
      newPermissions.delete(permission);
    } else {
      newPermissions.add(permission);
    }
    setSelectedPermissions(newPermissions);
  };

  const handleSuperAdminToggle = (checked: boolean) => {
    setIsSuperAdmin(checked);
    if (checked) {
      setNeverExpires(false);
      setExpiresInDays(Math.min(expiresInDays ?? SUPER_ADMIN_MAX_DAYS, SUPER_ADMIN_MAX_DAYS));
    }
  };

  return (
    <div className="space-y-6">
      {/* Header */}
      <div className="flex items-center gap-4">
        <button onClick={onBack} className="btn-secondary">
          ← Back
        </button>
        <div>
          <h2 className="text-xl font-semibold text-on-surface">Create API Token</h2>
          <p className="text-sm text-on-surface-variant mt-1">
            Generate a new API token for MCP clients and programmatic access
          </p>
        </div>
      </div>

      {/* Form */}
      <div className="bg-surface-container-low/60 border ghost-border rounded-lg p-6">
        <form onSubmit={handleSubmit} className="space-y-6">
          {createTokenMutation.error && (
            <div role="alert" className={`${ALERT_TONE.error.tone} border px-4 py-3 rounded`}>
              <AdminActionError error={createTokenMutation.error} fallback="Failed to create token" />
            </div>
          )}

          {/* Service Details */}
          <div className="space-y-4">
            <h3 className="text-lg font-medium text-on-surface">Service Details</h3>

            <Input
              id="serviceName"
              label="Service Name *"
              type="text"
              required
              placeholder="e.g., pierre_admin_service, api_gateway"
              value={serviceName}
              onChange={(e) => setServiceName(e.target.value)}
              helpText="A unique identifier for the service that will use this token"
            />

            <Textarea
              id="serviceDescription"
              label="Description"
              rows={3}
              placeholder="Brief description of the service and its purpose"
              value={serviceDescription}
              onChange={(e) => setServiceDescription(e.target.value)}
            />
          </div>

          {/* Admin Level */}
          <div className="space-y-4">
            <h3 className="text-lg font-medium text-on-surface">Admin Level</h3>

            <div className="space-y-3">
              <label className="flex items-start gap-3">
                <input
                  type="checkbox"
                  checked={isSuperAdmin}
                  onChange={(e) => handleSuperAdminToggle(e.target.checked)}
                  className="mt-1 rounded ghost-border bg-surface-container-high text-primary focus:ring-primary"
                />
                <div>
                  <div className="font-medium text-on-surface">Super Admin API Token</div>
                  <p className="text-sm text-on-surface-variant">
                    Grants all permissions for at most {SUPER_ADMIN_MAX_DAYS} days. You confirm it with your passkey.
                  </p>
                </div>
              </label>

              {isSuperAdmin && (
                <div className={`${ALERT_TONE.error.tone} border rounded-lg p-4`}>
                  <div className="flex items-start gap-3">
                    <svg className="w-6 h-6 mt-0.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-2.5L13.732 4c-.77-.833-1.732-.833-2.5 0L4.732 16.5c-.77.833.192 2.5 1.732 2.5z" />
                    </svg>
                    <div>
                      <h4 className="font-medium">Danger Zone</h4>
                      <p className="text-sm text-on-surface mt-1">
                        Super admin API tokens have unrestricted access to all system operations.
                        Only create these for trusted, critical services.
                      </p>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </div>

          {/* Permissions */}
          {!isSuperAdmin && (
            <div className="space-y-4">
              <h3 className="text-lg font-medium text-on-surface">Permissions</h3>
              <p className="text-sm text-on-surface-variant">
                Select the specific permissions this token should have
              </p>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                {Object.entries(PERMISSION_DESCRIPTIONS).map(([permission, info]) => (
                  <label key={permission} className="flex items-start gap-3 p-3 border ghost-border rounded-lg hover:bg-surface-container-low cursor-pointer">
                    <input
                      type="checkbox"
                      checked={selectedPermissions.has(permission as AdminPermission)}
                      onChange={() => handlePermissionToggle(permission as AdminPermission)}
                      className="mt-1 rounded ghost-border bg-surface-container-high text-primary focus:ring-primary"
                    />
                    <div className="flex-1">
                      <div className={`font-medium ${info.danger ? 'text-error' : 'text-on-surface'}`}>
                        {info.label}
                        {info.danger && (
                          <span className={`ml-2 text-xs px-1.5 py-0.5 rounded ${BADGE_TONE.error.tone}`}>
                            High Risk
                          </span>
                        )}
                      </div>
                      <p className="text-sm text-on-surface-variant mt-1">
                        {info.description}
                      </p>
                    </div>
                  </label>
                ))}
              </div>

              {selectedPermissions.size === 0 && (
                <div className={`${ALERT_TONE.warning.tone} border rounded-lg p-3`}>
                  <p className="text-sm">
                    At least one permission must be selected for the token to be useful.
                  </p>
                </div>
              )}
            </div>
          )}

          {/* Expiration */}
          <div className="space-y-4">
            <h3 className="text-lg font-medium text-on-surface">Expiration</h3>

            <div className="space-y-3">
              {!isSuperAdmin && (
                <label className="flex items-center gap-3 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={neverExpires}
                    onChange={(e) => {
                      setNeverExpires(e.target.checked);
                      if (e.target.checked) {
                        setExpiresInDays(null);
                      } else {
                        setExpiresInDays(365);
                      }
                    }}
                    className="rounded ghost-border bg-surface-container-high text-primary focus:ring-primary"
                  />
                  <span className="font-medium text-on-surface">Never expires</span>
                </label>
              )}

              {!neverExpires && (
                <div className="w-48">
                  <Input
                    id="expiresInDays"
                    label="Expires in (days)"
                    type="number"
                    min="1"
                    max={isSuperAdmin ? SUPER_ADMIN_MAX_DAYS : 3650}
                    required={isSuperAdmin}
                    value={expiresInDays || ''}
                    onChange={(e) => setExpiresInDays(e.target.value ? parseInt(e.target.value) : null)}
                    helpText={
                      isSuperAdmin
                        ? `1 to ${SUPER_ADMIN_MAX_DAYS} days for a super-admin token`
                        : 'Recommended: 365 days (1 year) for production services'
                    }
                  />
                </div>
              )}
            </div>
          </div>

          {/* Actions */}
          <div className="flex items-center gap-3 pt-4 border-t ghost-border">
            <button
              type="submit"
              disabled={
                createTokenMutation.isPending || 
                !serviceName.trim() || 
                (!isSuperAdmin && selectedPermissions.size === 0)
              }
              className="btn-primary disabled:opacity-50"
            >
              {createTokenMutation.isPending ? 'Creating API Token...' : 'Create API Token'}
            </button>
            <button
              type="button"
              onClick={onBack}
              disabled={createTokenMutation.isPending}
              className="btn-secondary"
            >
              Cancel
            </button>
          </div>
        </form>
      </div>

      {/* Security Reminder */}
      <div className="bg-primary-container border border-primary/20 rounded-lg p-4">
        <h4 className="font-medium text-primary mb-2">Security Reminder</h4>
        <ul className="text-sm text-on-surface space-y-1">
          <li>• The API token will be shown only once after creation</li>
          <li>• Store the token securely in your environment</li>
          <li>• Never commit API tokens to version control</li>
          <li>• Use HTTPS when transmitting API tokens</li>
          <li>• Regularly rotate tokens for better security</li>
        </ul>
      </div>
    </div>
  );
}