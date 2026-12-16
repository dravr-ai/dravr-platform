// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState, useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import { adminApi, coachAccessAdminApi } from '../services/api';
import type { User } from '../types/api';
import { Button, Input } from './ui';
import PendingUsersList from './PendingUsersList';
import PreApprovedEmails from './PreApprovedEmails';
import SignupCodes from './SignupCodes';
import AlphaCohort from './AlphaCohort';
import CoachAccessRequests from './CoachAccessRequests';
import NewUsersView from './NewUsersView';
import UserApprovalModal from './UserApprovalModal';
import UserDetailDrawer from './UserDetailDrawer';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { formatDateTime } from '@pierre/chat-utils';
import { ADMIN_LOCALE } from '../utils/adminLocale';
import { offersSuspend } from '../utils/suspendOffer';
import { useAuth } from '../hooks/useAuth';
import { adminTierLabel } from '../utils/adminTier';

type UserTab = 'pending' | 'new_users' | 'preapproved' | 'signup_codes' | 'alpha_cohort' | 'coach_access' | 'active' | 'suspended' | 'all';

export default function UserManagement() {
  const [activeTab, setActiveTab] = useState<UserTab>('pending');
  const [selectedUser, setSelectedUser] = useState<User | null>(null);
  const [modalAction, setModalAction] = useState<'approve' | 'suspend'>('approve');
  const [isModalOpen, setIsModalOpen] = useState(false);
  const [isDrawerOpen, setIsDrawerOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  // The signed-in admin: its own row is never offered Suspend.
  const { user: viewer } = useAuth();

  // Queries for different user types
  const { data: pendingUsers = [], isLoading: pendingLoading } = useQuery<User[]>({
    queryKey: QUERY_KEYS.adminUsers.pending(),
    queryFn: () => adminApi.getPendingUsers(),
    refetchInterval: 30000,
  });

  const { data: allUsers = [], isLoading: allUsersLoading } = useQuery<User[]>({
    queryKey: QUERY_KEYS.adminUsers.list(),
    queryFn: () => adminApi.getAllUsers(),
    refetchInterval: 60000,
  });

  // Coach-access requests waiting for an admin (carnet#738). The view
  // shares this query, so the tab count and the queue never disagree.
  const { data: coachAccessRequests = [] } = useQuery({
    queryKey: QUERY_KEYS.adminUsers.coachAccess('pending'),
    queryFn: () => coachAccessAdminApi.list('pending'),
    refetchInterval: 60000,
  });

  // Filter users based on active tab and search query
  const filteredUsers = useMemo(() => {
    let users: User[] = [];

    switch (activeTab) {
      case 'pending':
        users = pendingUsers;
        break;
      case 'active':
        users = allUsers.filter(user => user.user_status === 'active');
        break;
      case 'suspended':
        users = allUsers.filter(user => user.user_status === 'suspended');
        break;
      case 'all':
        users = allUsers;
        break;
    }

    if (searchQuery.trim()) {
      const query = searchQuery.toLowerCase();
      users = users.filter(user =>
        user.email.toLowerCase().includes(query) ||
        (user.display_name?.toLowerCase().includes(query))
      );
    }

    return users;
  }, [activeTab, pendingUsers, allUsers, searchQuery]);

  const tabs: Array<{ id: UserTab; name: string; count: number; icon: React.ReactNode }> = [
    {
      id: 'pending',
      name: 'Pending',
      count: pendingUsers.length,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z" />
        </svg>
      )
    },
    {
      id: 'new_users',
      name: 'New users',
      // A report, not a queue: the view shows its own counts.
      count: 0,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13 7h8m0 0v8m0-8l-8 8-4-4-6 6" />
        </svg>
      )
    },
    {
      id: 'preapproved',
      name: 'Pre-approved',
      // The allow-list is not a user listing, so it carries no count here; the
      // view owns its own query and shows the total in its own header.
      count: 0,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M16 12a4 4 0 10-8 0 4 4 0 008 0zm0 0v1.5a2.5 2.5 0 005 0V12a9 9 0 10-9 9m4.5-1.206a8.959 8.959 0 01-4.5 1.207" />
        </svg>
      )
    },
    {
      id: 'signup_codes',
      name: 'Signup codes',
      // Like the allow-list, the codes are not a user listing: the view owns
      // its query and shows the total in its own header.
      count: 0,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z" />
        </svg>
      )
    },
    {
      id: 'alpha_cohort',
      name: 'Alpha cohort',
      // Like the codes, the cohort view owns its query and shows its totals.
      count: 0,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M11.049 2.927c.3-.921 1.603-.921 1.902 0l1.519 4.674a1 1 0 00.95.69h4.915c.969 0 1.371 1.24.588 1.81l-3.976 2.888a1 1 0 00-.363 1.118l1.518 4.674c.3.922-.755 1.688-1.538 1.118l-3.976-2.888a1 1 0 00-1.176 0l-3.976 2.888c-.783.57-1.838-.197-1.538-1.118l1.518-4.674a1 1 0 00-.363-1.118l-3.976-2.888c-.784-.57-.38-1.81.588-1.81h4.914a1 1 0 00.951-.69l1.519-4.674z" />
        </svg>
      )
    },
    {
      id: 'coach_access',
      name: 'Coach access',
      count: coachAccessRequests.length,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z" />
        </svg>
      )
    },
    {
      id: 'active',
      name: 'Active',
      count: allUsers.filter(u => u.user_status === 'active').length,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z" />
        </svg>
      )
    },
    {
      id: 'suspended',
      name: 'Suspended',
      count: allUsers.filter(u => u.user_status === 'suspended').length,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M18.364 18.364A9 9 0 005.636 5.636m12.728 12.728L5.636 5.636m12.728 12.728L18.364 5.636M5.636 18.364l12.728-12.728" />
        </svg>
      )
    },
    {
      id: 'all',
      name: 'All Users',
      count: allUsers.length,
      icon: (
        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z" />
        </svg>
      )
    }
  ];

  const handleUserAction = (user: User, action: 'approve' | 'suspend') => {
    setSelectedUser(user);
    setModalAction(action);
    setIsModalOpen(true);
    setIsDrawerOpen(false);
  };

  const handleCloseModal = () => {
    setIsModalOpen(false);
    setSelectedUser(null);
  };

  const handleOpenDrawer = (user: User) => {
    setSelectedUser(user);
    setIsDrawerOpen(true);
  };

  const handleCloseDrawer = () => {
    setIsDrawerOpen(false);
    setSelectedUser(null);
  };

  const getStatusBadgeVariant = (status: string) => {
    switch (status) {
      case 'pending': return 'warning';
      case 'active': return 'success';
      case 'suspended': return 'destructive';
      default: return 'secondary';
    }
  };
  // Status is a dot and a word (DESIGN.md "Status"), never a tinted chip.
  const STATUS_DOT: Record<ReturnType<typeof getStatusBadgeVariant>, string> = {
    warning: 'bg-warning',
    success: 'bg-success',
    destructive: 'bg-error',
    secondary: 'bg-outline-variant',
  };

  // One tab bar, shared by every view below: this markup used to exist twice,
  // which is how a tab added to one view could go missing from the other.
  const tabNav = (
    <div className="border-b ghost-border">
      <nav className="-mb-px flex space-x-8">
        {tabs.map((tab) => (
          <button
            key={tab.id}
            onClick={() => setActiveTab(tab.id)}
            className={`py-2 px-1 border-b-2 font-medium text-sm flex items-center space-x-2 ${
              activeTab === tab.id
                ? 'border-primary text-primary'
                : 'border-transparent text-on-surface-variant hover:text-on-surface hover:border-outline-variant'
            }`}
          >
            {tab.icon}
            <span>{tab.name}</span>
            {tab.count > 0 && (
              <span className={`font-mono text-xs ${tab.id === 'pending' ? 'text-on-warning-container' : 'text-outline'}`}>
                {tab.count}
              </span>
            )}
          </button>
        ))}
      </nav>
    </div>
  );

  // Show pending users component for pending tab
  if (activeTab === 'pending') {
    return (
      <div className="space-y-6">
        {tabNav}
        <PendingUsersList />
      </div>
    );
  }

  // The accounts created in a window and how far each got (Postgres-backed).
  if (activeTab === 'new_users') {
    return (
      <div className="space-y-6">
        {tabNav}
        <NewUsersView />
      </div>
    );
  }

  // The standing allow-list: addresses allowed before the person registers.
  if (activeTab === 'preapproved') {
    return (
      <div className="space-y-6">
        {tabNav}
        <PreApprovedEmails />
      </div>
    );
  }

  // Signup codes (carnet#1128): minted here, or a coach's approving group code.
  if (activeTab === 'signup_codes') {
    return (
      <div className="space-y-6">
        {tabNav}
        <SignupCodes />
      </div>
    );
  }

  // The alpha cohort (carnet#2026): invite a tester, see every membership.
  if (activeTab === 'alpha_cohort') {
    return (
      <div className="space-y-6">
        {tabNav}
        <AlphaCohort />
      </div>
    );
  }

  // Coaches asking for coach access, granted or declined by an admin.
  if (activeTab === 'coach_access') {
    return (
      <div className="space-y-6">
        {tabNav}
        <CoachAccessRequests />
      </div>
    );
  }

  // For other tabs, show the general user list
  const isLoading = pendingLoading || allUsersLoading;

  return (
    <div className="space-y-6">
      {/* Tabs - Dark Theme */}
      {tabNav}

      {/* Search Bar - Dark Theme */}
      <div className="flex justify-between items-center">
        <div className="flex-1 max-w-lg">
          <Input
            type="search"
            leftIcon={
              <svg className="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z" />
              </svg>
            }
            placeholder="Search users by email or name..."
            aria-label="Search users by email or name"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
          />
        </div>
        <div className="ml-4 text-sm text-outline">
          {filteredUsers.length} users
        </div>
      </div>

      {/* User List - Dark Theme */}
      {isLoading ? (
        <div>
          {[...Array(5)].map((_, i) => (
            <div key={i} className="flex animate-pulse items-center justify-between border-t ghost-border-faint py-3 first:border-t-0">
              <div className="space-y-2">
                <div className="h-3 w-48 rounded bg-surface-container-high"></div>
                <div className="h-3 w-32 rounded bg-surface-container-high"></div>
              </div>
              <div className="h-7 w-20 rounded bg-surface-container-high"></div>
            </div>
          ))}
        </div>
      ) : filteredUsers.length === 0 ? (
        // One sentence where the rows would be, and the reason in the caption size.
        <div className="py-3">
          <p className="text-sm text-on-surface-variant">
            {searchQuery ? 'No users found' : `No ${activeTab} users`}
          </p>
          <p className="mt-0.5 text-xs text-outline">
            {searchQuery ? 'Try adjusting your search terms' : `No users with ${activeTab} status`}
          </p>
        </div>
      ) : (
        <div>
          {filteredUsers.map((user) => (
            <div
              key={user.id}
              className="flex cursor-pointer items-start justify-between border-t ghost-border-faint py-3 transition-colors first:border-t-0 hover:bg-surface-container-low/60"
              onClick={() => handleOpenDrawer(user)}
            >
              <div className="flex justify-between items-start w-full">
                <div className="flex-1">
                  <div className="flex items-center space-x-2 mb-0.5">
                    <h2 className="font-sans text-sm font-medium tracking-normal text-on-surface">
                      {user.display_name || 'Unnamed User'}
                    </h2>
                    <span className="inline-flex items-center gap-1.5 text-xs text-on-surface-variant">
                      <span
                        aria-hidden="true"
                        className={`h-1.5 w-1.5 rounded-full ${STATUS_DOT[getStatusBadgeVariant(user.user_status || user.status || 'pending')]}`}
                      />
                      {user.user_status || user.status || 'pending'}
                    </span>
                    <span className="text-xs text-outline">{adminTierLabel(user.tier)}</span>
                  </div>
                  <p className="text-sm text-on-surface-variant mb-1">{user.email}</p>
                  <div className="flex items-center space-x-4 text-xs text-outline">
                    <span>Registered: {formatDateTime(user.created_at, ADMIN_LOCALE)}</span>
                    <span>Last active: {user.last_active ? formatDateTime(user.last_active, ADMIN_LOCALE) : 'Never'}</span>
                    {user.approved_by && (
                      <span>Approved: {formatDateTime(user.approved_at!, ADMIN_LOCALE)}</span>
                    )}
                  </div>
                </div>

                <div className="flex space-x-2 ml-4" onClick={(e) => e.stopPropagation()}>
                  {user.user_status === 'pending' && (
                    <Button
                      onClick={() => handleUserAction(user, 'approve')}
                      size="sm"
                      className="bg-success hover:bg-success text-on-primary"
                    >
                      Approve
                    </Button>
                  )}
                  {offersSuspend(user, viewer) && (
                    <Button
                      onClick={() => handleUserAction(user, 'suspend')}
                      size="sm"
                      variant="danger-outline"
                    >
                      Suspend
                    </Button>
                  )}
                  {user.user_status === 'suspended' && (
                    <Button
                      onClick={() => handleUserAction(user, 'approve')}
                      size="sm"
                      className="bg-success hover:bg-success text-on-primary"
                    >
                      Reactivate
                    </Button>
                  )}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}

      <UserApprovalModal
        user={selectedUser}
        isOpen={isModalOpen}
        onClose={handleCloseModal}
        action={modalAction}
      />

      <UserDetailDrawer
        user={selectedUser}
        isOpen={isDrawerOpen}
        onClose={handleCloseDrawer}
        onAction={handleUserAction}
      />
    </div>
  );
}
