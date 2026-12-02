// ABOUTME: Admin System Agents management UI component
// ABOUTME: Provides CRUD operations for system agents and user assignments
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState, useEffect, useId } from 'react';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { adminApi } from '../services/api';
import type { Agent, User } from '../types/api';
import { Alert, BADGE_TONE, Card, Button, Select, Textarea, Input } from './ui';
import { clsx } from 'clsx';
import { coachCategoryTone } from './coachCategory';
import { COACH_CATEGORY_LABEL_KEY, QUERY_KEYS } from '@pierre/shared-constants';
import { ADMIN_LOCALE, describeAdminError } from '../utils/adminLocale';
import { useDialog } from '../hooks/useDialog';

// The select submits the slug the API stores, so an edited agent's own
// category matches an option.
const COACH_CATEGORY_OPTIONS = Object.keys(COACH_CATEGORY_LABEL_KEY).map((slug) => ({
  value: slug,
  label: slug.charAt(0).toUpperCase() + slug.slice(1),
}));

interface AgentFormData {
  title: string;
  description: string;
  system_prompt: string;
  category: string;
  tags: string;
  visibility: string;
}

const defaultFormData: AgentFormData = {
  title: '',
  description: '',
  system_prompt: '',
  category: 'training',
  tags: '',
  visibility: 'tenant',
};

export default function SystemCoachesTab() {
  const queryClient = useQueryClient();
  const [selectedCoach, setSelectedCoach] = useState<Agent | null>(null);
  const [isEditing, setIsEditing] = useState(false);
  const [isCreating, setIsCreating] = useState(false);
  const [formData, setFormData] = useState<AgentFormData>(defaultFormData);
  const [showAssignModal, setShowAssignModal] = useState(false);
  const [selectedUserIds, setSelectedUserIds] = useState<string[]>([]);
  const assignTitleId = useId();

  // Fetch system agents
  const { data: coachesData, isLoading: coachesLoading } = useQuery({
    queryKey: QUERY_KEYS.adminCoaches.system(),
    queryFn: () => adminApi.getSystemCoaches(),
  });

  // Fetch all users for assignment
  const { data: usersData } = useQuery({
    queryKey: QUERY_KEYS.adminCoaches.allUsers(),
    queryFn: () => adminApi.getAllUsers(),
    enabled: showAssignModal,
  });

  // Fetch assignments for selected agent
  const { data: assignmentsData, refetch: refetchAssignments } = useQuery({
    queryKey: QUERY_KEYS.coaches.assignments(selectedCoach?.id),
    queryFn: () => selectedCoach ? adminApi.getCoachAssignments(selectedCoach.id) : null,
    enabled: !!selectedCoach,
  });

  // Create mutation
  const createMutation = useMutation({
    mutationFn: (data: typeof formData) => adminApi.createSystemCoach({
      title: data.title,
      description: data.description || undefined,
      system_prompt: data.system_prompt,
      category: data.category,
      tags: data.tags.split(',').map(t => t.trim()).filter(Boolean),
      visibility: data.visibility,
    }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminCoaches.system() });
      setIsCreating(false);
      setFormData(defaultFormData);
    },
  });

  // Update mutation
  const updateMutation = useMutation({
    mutationFn: ({ id, data }: { id: string; data: typeof formData }) => adminApi.updateSystemCoach(id, {
      title: data.title,
      description: data.description || undefined,
      system_prompt: data.system_prompt,
      category: data.category,
      tags: data.tags.split(',').map(t => t.trim()).filter(Boolean),
    }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminCoaches.system() });
      setIsEditing(false);
      if (selectedCoach) {
        // The agent may have been closed by the time the saved one arrives.
        adminApi.getSystemCoach(selectedCoach.id).then((saved) =>
          setSelectedCoach((open) => (open?.id === saved.id ? saved : open)),
        );
      }
    },
  });

  // Delete mutation
  const deleteMutation = useMutation({
    mutationFn: (id: string) => adminApi.deleteSystemCoach(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.adminCoaches.system() });
      setSelectedCoach(null);
    },
  });

  // Assign mutation
  const assignMutation = useMutation({
    mutationFn: ({ agentId, userIds }: { agentId: string; userIds: string[] }) =>
      adminApi.assignCoachToUsers(agentId, userIds),
    onSuccess: () => {
      refetchAssignments();
      setShowAssignModal(false);
      setSelectedUserIds([]);
    },
  });

  // Unassign mutation
  const unassignMutation = useMutation({
    mutationFn: ({ agentId, userIds }: { agentId: string; userIds: string[] }) =>
      adminApi.unassignCoachFromUsers(agentId, userIds),
    onSuccess: () => {
      refetchAssignments();
    },
  });

  // Leaving while a request runs would lose the answer, and a late success
  // would close whatever is open by then: every way out waits for it.
  const detailBusy = deleteMutation.isPending || unassignMutation.isPending;
  const formBusy = createMutation.isPending || updateMutation.isPending;
  const formError = isCreating ? createMutation.error : updateMutation.error;

  // A refusal belongs to the agent and the attempt it was about.
  const clearDetailRefusals = () => {
    deleteMutation.reset();
    unassignMutation.reset();
  };

  const openCoach = (coach: Agent) => {
    clearDetailRefusals();
    setSelectedCoach(coach);
  };

  const startEditing = () => {
    clearDetailRefusals();
    setIsEditing(true);
  };

  const closeForm = () => {
    createMutation.reset();
    updateMutation.reset();
    setIsCreating(false);
    setIsEditing(false);
    setFormData(defaultFormData);
  };

  const closeAssignModal = () => {
    if (assignMutation.isPending) return;
    assignMutation.reset();
    setShowAssignModal(false);
    setSelectedUserIds([]);
  };
  // Focus trap, focus restore, Escape and the scroll lock: one layer on the
  // same stack as every other dialog.
  const { containerRef: assignModalRef } = useDialog({ open: showAssignModal, onClose: closeAssignModal });

  // Load form data when editing
  useEffect(() => {
    if (isEditing && selectedCoach) {
      setFormData({
        title: selectedCoach.title,
        description: selectedCoach.description || '',
        system_prompt: selectedCoach.system_prompt,
        category: selectedCoach.category,
        tags: selectedCoach.tags.join(', '),
        visibility: selectedCoach.visibility || 'private',
      });
    }
  }, [isEditing, selectedCoach]);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (isCreating) {
      createMutation.mutate(formData);
    } else if (isEditing && selectedCoach) {
      updateMutation.mutate({ id: selectedCoach.id, data: formData });
    }
  };

  const handleDelete = () => {
    if (selectedCoach && confirm(`Delete agent "${selectedCoach.title}"? This cannot be undone.`)) {
      deleteMutation.mutate(selectedCoach.id);
    }
  };

  const handleAssign = () => {
    if (selectedCoach && selectedUserIds.length > 0) {
      assignMutation.mutate({ agentId: selectedCoach.id, userIds: selectedUserIds });
    }
  };

  const handleUnassign = (userId: string) => {
    if (selectedCoach && confirm('Remove this user\'s access to the agent?')) {
      unassignMutation.mutate({ agentId: selectedCoach.id, userIds: [userId] });
    }
  };

  const coaches = coachesData?.agents || [];
  const users = usersData || [];
  const assignments = assignmentsData?.assignments || [];
  const assignedUserIds = new Set(assignments.map(a => a.user_id));

  // Agent list view
  if (!selectedCoach && !isCreating) {
    return (
      <div className="space-y-6">
        {/* Toolbar */}
        <div className="flex items-center justify-end">
          <Button
            onClick={() => {
              setFormData(defaultFormData);
              setIsCreating(true);
            }}
            className="flex items-center gap-2"
          >
            <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4v16m8-8H4" />
            </svg>
            Create Agent
          </Button>
        </div>

        {/* Agents Grid */}
        {coachesLoading ? (
          <div className="flex justify-center py-12">
            <div className="pierre-spinner w-8 h-8"></div>
          </div>
        ) : coaches.length === 0 ? (
          <Card variant="dark" className="text-center py-12">
            <div className="w-16 h-16 mx-auto mb-4 rounded-full bg-surface-container-high flex items-center justify-center">
              <svg className="w-8 h-8 text-on-surface-variant" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0z" />
              </svg>
            </div>
            <h2 className="text-lg font-medium text-on-surface mb-2">No system agents</h2>
            <p className="text-on-surface-variant mb-4">
              Create your first system agent to provide AI personas to your users.
            </p>
            <Button onClick={() => setIsCreating(true)}>Create Your First Agent</Button>
          </Card>
        ) : (
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
            {coaches.map((coach) => (
              <div
                key={coach.id}
                className="cursor-pointer hover:border-primary/40 transition-colors card-dark"
                onClick={() => openCoach(coach)}
              >
                <div className="flex items-start justify-between mb-3">
                  <div className="flex-1 min-w-0">
                    <h2 className="font-semibold text-on-surface truncate">{coach.title}</h2>
                    <div className="flex items-center gap-1.5 mt-1">
                      <span className={clsx(
                        'inline-block px-2 py-0.5 text-xs font-medium rounded-full',
                        BADGE_TONE[coachCategoryTone(coach.category)].tone
                      )}>
                        {coach.category}
                      </span>
                      {coach.source && coach.source !== 'custom' && (
                        <span className={clsx(
                          'inline-block px-1.5 py-0.5 text-xs font-medium rounded',
                          BADGE_TONE[coach.source === 'contremaitre' ? 'success' : 'secondary'].tone
                        )}>
                          {coach.source === 'contremaitre' ? 'git' : coach.source}
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="flex items-center gap-1 text-outline">
                    <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 5l7 7-7 7" />
                    </svg>
                  </div>
                </div>
                {coach.description && (
                  <p className="text-sm text-on-surface-variant line-clamp-2 mb-3">{coach.description}</p>
                )}
                <div className="flex items-center gap-4 text-xs text-outline">
                  <span className="flex items-center gap-1">
                    <svg className="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M7 7h.01M7 3h5c.512 0 1.024.195 1.414.586l7 7a2 2 0 010 2.828l-7 7a2 2 0 01-2.828 0l-7-7A1.994 1.994 0 013 12V7a4 4 0 014-4z" />
                    </svg>
                    {coach.token_count.toLocaleString(ADMIN_LOCALE)} tokens
                  </span>
                  <span className="flex items-center gap-1">
                    <svg className="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" />
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z" />
                    </svg>
                    {coach.use_count} uses
                  </span>
                </div>
                {coach.tags.length > 0 && (
                  <div className="flex flex-wrap gap-1 mt-3">
                    {coach.tags.slice(0, 3).map((tag) => (
                      <span key={tag} className="px-2 py-0.5 text-xs bg-surface-container-high text-on-surface-variant rounded">
                        {tag}
                      </span>
                    ))}
                    {coach.tags.length > 3 && (
                      <span className="px-2 py-0.5 text-xs bg-surface-container-high text-outline rounded">
                        +{coach.tags.length - 3}
                      </span>
                    )}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    );
  }

  // Create/Edit form view
  if (isCreating || isEditing) {
    return (
      <div className="space-y-6">
        {/* Back button */}
        <button
          onClick={closeForm}
          disabled={formBusy}
          className="flex items-center gap-2 text-on-surface-variant hover:text-primary transition-colors disabled:opacity-50"
        >
          <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 19l-7-7 7-7" />
          </svg>
          Back to Agents
        </button>

        <Card variant="dark">
          <h2 className="text-xl font-semibold text-on-surface mb-6">
            {isCreating ? 'Create System Agent' : `Edit "${selectedCoach?.title}"`}
          </h2>

          <form onSubmit={handleSubmit} className="space-y-6">
            {/* Title */}
            <Input
              label="Title *"
              type="text"
              value={formData.title}
              onChange={(e) => setFormData({ ...formData, title: e.target.value })}
              placeholder="e.g., Marathon Training Agent"
              required
            />

            {/* Description */}
            <Textarea
              label="Description"
              value={formData.description}
              onChange={(e) => setFormData({ ...formData, description: e.target.value })}
              rows={2}
              placeholder="Brief description of the agent's specialty..."
            />

            {/* System Prompt */}
            <Textarea
              label="System Prompt *"
              value={formData.system_prompt}
              onChange={(e) => setFormData({ ...formData, system_prompt: e.target.value })}
              className="font-mono"
              rows={8}
              placeholder="You are Dravr, specializing in marathon training with expertise in..."
              required
              helpText={`Estimated tokens: ${estimateTokenCount(formData.system_prompt).toLocaleString(ADMIN_LOCALE)}`}
            />

            {/* Category and Visibility */}
            <div className="grid grid-cols-2 gap-4">
              <Select
                label="Category"
                value={formData.category}
                onChange={(e) => setFormData({ ...formData, category: e.target.value })}
                options={COACH_CATEGORY_OPTIONS}
              />
              <Select
                label="Visibility"
                value={formData.visibility}
                onChange={(e) => setFormData({ ...formData, visibility: e.target.value })}
                disabled={isEditing}
                options={[
                  { value: 'tenant', label: 'Tenant Only' },
                  { value: 'global', label: 'Global (All Tenants)' },
                ]}
              />
            </div>

            {/* Tags */}
            <Input
              label="Tags"
              type="text"
              value={formData.tags}
              onChange={(e) => setFormData({ ...formData, tags: e.target.value })}
              placeholder="marathon, endurance, beginner (comma-separated)"
            />

            {formError && (
              <Alert tone="error" role="alert" className="border">
                {describeAdminError(
                  formError,
                  isCreating
                    ? 'Could not create the agent. Please try again.'
                    : 'Could not save the agent. Please try again.',
                )}
              </Alert>
            )}

            {/* Actions */}
            <div className="flex items-center gap-3 pt-4 border-t ghost-border">
              <Button
                type="submit"
                disabled={formBusy}
              >
                {formBusy ? (
                  <span className="flex items-center gap-2">
                    <div className="pierre-spinner w-4 h-4"></div>
                    Saving...
                  </span>
                ) : (
                  isCreating ? 'Create Agent' : 'Save Changes'
                )}
              </Button>
              <Button
                type="button"
                variant="secondary"
                onClick={closeForm}
                disabled={formBusy}
              >
                Cancel
              </Button>
            </div>
          </form>
        </Card>
      </div>
    );
  }

  // Agent detail view - TypeScript guard for selectedCoach
  if (!selectedCoach) {
    return null;
  }

  return (
    <div className="space-y-6">
      {/* Back button */}
      <button
        onClick={() => setSelectedCoach(null)}
        disabled={detailBusy}
        className="flex items-center gap-2 text-on-surface-variant hover:text-primary transition-colors disabled:opacity-50"
      >
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 19l-7-7 7-7" />
        </svg>
        Back to Agents
      </button>

      {/* Coach Details Card */}
      <Card variant="dark">
        <div className="flex items-start justify-between mb-6">
          <div>
            <div className="flex items-center gap-3">
              <h2 className="text-2xl font-semibold text-on-surface">{selectedCoach.title}</h2>
              <span className={clsx(
                'px-2 py-1 text-xs font-medium rounded-full',
                BADGE_TONE[coachCategoryTone(selectedCoach.category)].tone
              )}>
                {selectedCoach.category}
              </span>
            </div>
            {selectedCoach.description && (
              <p className="text-on-surface-variant mt-2">{selectedCoach.description}</p>
            )}
          </div>
          <div className="flex items-center gap-2">
            <Button
              variant="secondary"
              onClick={startEditing}
              disabled={detailBusy}
            >
              <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M11 5H6a2 2 0 00-2 2v11a2 2 0 002 2h11a2 2 0 002-2v-5m-1.414-9.414a2 2 0 112.828 2.828L11.828 15H9v-2.828l8.586-8.586z" />
              </svg>
              Edit
            </Button>
            <Button
              variant="danger"
              onClick={handleDelete}
              disabled={detailBusy}
            >
              {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
            </Button>
          </div>
        </div>

        {/* The server refuses to delete an agent a coaching group runs (carnet#1923) */}
        {deleteMutation.isError && (
          <Alert tone="error" role="alert" className="mb-6 border">
            {describeAdminError(deleteMutation.error, 'Could not delete the agent. Please try again.')}
          </Alert>
        )}

        {/* Stats */}
        <div className="grid grid-cols-4 gap-4 mb-6 p-4 bg-surface-container-low rounded-lg border ghost-border">
          <div className="text-center">
            <div className="text-2xl font-bold text-primary">{selectedCoach.token_count.toLocaleString(ADMIN_LOCALE)}</div>
            <div className="text-xs text-outline">Tokens</div>
          </div>
          <div className="text-center">
            <div className="text-2xl font-bold text-on-surface">{selectedCoach.use_count}</div>
            <div className="text-xs text-outline">Uses</div>
          </div>
          <div className="text-center">
            <div className="text-2xl font-bold text-on-surface">{assignments.length}</div>
            <div className="text-xs text-outline">Assigned Users</div>
          </div>
          <div className="text-center">
            <div className="text-sm font-medium text-on-surface">
              {selectedCoach.visibility === 'global' ? 'Global' : 'Tenant'}
            </div>
            <div className="text-xs text-outline">Visibility</div>
          </div>
        </div>

        {/* System Prompt */}
        <div className="mb-6">
          <h3 className="text-sm font-medium text-on-surface mb-2">System Prompt</h3>
          <div className="p-4 bg-surface-container-low rounded-lg font-mono text-sm text-on-surface whitespace-pre-wrap max-h-48 overflow-y-auto border ghost-border scrollbar-dark">
            {selectedCoach.system_prompt}
          </div>
        </div>

        {/* Tags */}
        {selectedCoach.tags.length > 0 && (
          <div className="mb-6">
            <h3 className="text-sm font-medium text-on-surface mb-2">Tags</h3>
            <div className="flex flex-wrap gap-2">
              {selectedCoach.tags.map((tag) => (
                <span key={tag} className={`${BADGE_TONE.neutral.tone} px-3 py-1 text-sm rounded-full`}>
                  {tag}
                </span>
              ))}
            </div>
          </div>
        )}

        {/* Timestamps */}
        <div className="grid grid-cols-2 gap-4 text-sm text-outline pt-4 border-t ghost-border">
          <div>
            <span className="font-medium text-on-surface-variant">Created:</span>{' '}
            {new Date(selectedCoach.created_at).toLocaleString(ADMIN_LOCALE)}
          </div>
          <div>
            <span className="font-medium text-on-surface-variant">Last Updated:</span>{' '}
            {new Date(selectedCoach.updated_at).toLocaleString(ADMIN_LOCALE)}
          </div>
        </div>
      </Card>

      {/* Assignments Card */}
      <Card variant="dark">
        <div className="flex items-center justify-between mb-4">
          <h3 className="text-lg font-semibold text-on-surface">User Assignments</h3>
          <Button onClick={() => setShowAssignModal(true)} disabled={detailBusy}>
            <svg className="w-4 h-4 mr-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M18 9v3m0 0v3m0-3h3m-3 0h-3m-2-5a4 4 0 11-8 0 4 4 0 018 0zM3 20a6 6 0 0112 0v1H3v-1z" />
            </svg>
            Assign Users
          </Button>
        </div>

        {unassignMutation.isError && (
          <Alert tone="error" role="alert" className="mb-4 border">
            {describeAdminError(unassignMutation.error, 'Could not remove the assignment. Please try again.')}
          </Alert>
        )}

        {assignments.length === 0 ? (
          <p className="text-outline text-center py-8">
            No users assigned to this agent yet. Click "Assign Users" to add access.
          </p>
        ) : (
          <div className="divide-y divide-outline-variant">
            {assignments.map((assignment) => (
              <div key={assignment.user_id} className="flex items-center justify-between py-3">
                <div>
                  <div className="font-medium text-on-surface">
                    {assignment.user_email || assignment.user_id}
                  </div>
                  <div className="text-xs text-outline">
                    Assigned {new Date(assignment.assigned_at).toLocaleDateString(ADMIN_LOCALE)}
                    {assignment.assigned_by && ` by ${assignment.assigned_by}`}
                  </div>
                </div>
                <button
                  onClick={() => handleUnassign(assignment.user_id)}
                  className="text-error hover:text-error transition-colors p-2"
                  title="Remove assignment"
                  disabled={detailBusy}
                >
                  <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M19 7l-.867 12.142A2 2 0 0116.138 21H7.862a2 2 0 01-1.995-1.858L5 7m5 4v6m4-6v6m1-10V4a1 1 0 00-1-1h-4a1 1 0 00-1 1v3M4 7h16" />
                  </svg>
                </button>
              </div>
            ))}
          </div>
        )}
      </Card>

      {/* Assign Users Modal */}
      {showAssignModal && (
        <div
          ref={assignModalRef}
          tabIndex={-1}
          role="dialog"
          aria-modal="true"
          aria-labelledby={assignTitleId}
          className="fixed inset-0 bg-black/70 flex items-center justify-center z-50 focus:outline-none"
        >
          <div className="bg-surface-container-low rounded-xl max-w-lg w-full mx-4 max-h-[80vh] flex flex-col border ghost-border">
            <div className="p-6 border-b ghost-border">
              <h3 id={assignTitleId} className="text-lg font-semibold text-on-surface">Assign Users to Agent</h3>
              <p className="text-sm text-on-surface-variant mt-1">
                Select users to give access to "{selectedCoach.title}"
              </p>
            </div>

            <div className="flex-1 overflow-y-auto p-6 scrollbar-dark">
              {users.length === 0 ? (
                <p className="text-center text-outline">Loading users...</p>
              ) : (
                <div className="space-y-2">
                  {users
                    .filter((user: User) => !assignedUserIds.has(user.id))
                    .map((user: User) => (
                      <label
                        key={user.id}
                        className={clsx(
                          'flex items-center gap-3 p-3 rounded-lg cursor-pointer transition-colors',
                          selectedUserIds.includes(user.id)
                            ? 'bg-primary/20 border-2 border-primary'
                            : 'bg-surface-container-low border-2 border-transparent hover:bg-surface-container'
                        )}
                      >
                        <input
                          type="checkbox"
                          checked={selectedUserIds.includes(user.id)}
                          onChange={(e) => {
                            if (e.target.checked) {
                              setSelectedUserIds([...selectedUserIds, user.id]);
                            } else {
                              setSelectedUserIds(selectedUserIds.filter(id => id !== user.id));
                            }
                          }}
                          className="w-4 h-4 text-primary focus:ring-primary rounded bg-surface-container-high ghost-border"
                        />
                        <div className="flex-1">
                          <div className="font-medium text-on-surface">{user.email}</div>
                          {user.display_name && (
                            <div className="text-sm text-on-surface-variant">{user.display_name}</div>
                          )}
                        </div>
                        <span className={clsx(
                          'px-2 py-0.5 text-xs rounded-full',
                          BADGE_TONE[user.user_status === 'active' ? 'success' : 'secondary'].tone
                        )}>
                          {user.user_status}
                        </span>
                      </label>
                    ))}
                </div>
              )}
            </div>

            {assignMutation.isError && (
              <Alert tone="error" role="alert" className="mx-6 mb-4 border">
                {describeAdminError(assignMutation.error, 'Could not assign the agent. Please try again.')}
              </Alert>
            )}

            <div className="p-6 border-t ghost-border flex items-center justify-between">
              <span className="text-sm text-on-surface-variant">
                {selectedUserIds.length} user{selectedUserIds.length !== 1 ? 's' : ''} selected
              </span>
              <div className="flex items-center gap-3">
                <Button variant="secondary" onClick={closeAssignModal} disabled={assignMutation.isPending}>
                  Cancel
                </Button>
                <Button
                  onClick={handleAssign}
                  disabled={selectedUserIds.length === 0 || assignMutation.isPending}
                >
                  {assignMutation.isPending ? 'Assigning...' : 'Assign Selected'}
                </Button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

// Simple token count estimation (roughly 4 chars per token)
function estimateTokenCount(text: string): number {
  return Math.ceil(text.length / 4);
}
