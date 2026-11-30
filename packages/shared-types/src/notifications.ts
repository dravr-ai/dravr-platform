// ABOUTME: Shared TypeScript types for push notification features
// ABOUTME: Device tokens, preferences, notification feed, and category types

// ========== ENUMS ==========

/** Notification categories matching backend NotificationCategory enum */
export type NotificationCategory =
  | 'training'
  | 'recovery'
  | 'coach'
  | 'achievement'
  | 'system';

/** Mobile device platform */
export type DevicePlatform = 'ios' | 'android';

// ========== DEVICE TOKEN TYPES ==========

/** A registered device for push notifications */
export interface DeviceToken {
  /** Unique device token identifier */
  id: string;
  /** User who owns this device */
  user_id: string;
  /** Tenant scope for multi-tenant isolation */
  tenant_id: string;
  /** Expo push token string (e.g. ExponentPushToken[...]) */
  expo_push_token: string;
  /** Device platform (ios or android) */
  platform: DevicePlatform;
  /** Human-readable device name */
  device_name: string | null;
  /** Whether this token is active for receiving notifications */
  active: boolean;
  /** When the token was first registered (ISO 8601) */
  created_at: string;
}

/** Request to register or update a device token */
export interface RegisterDeviceTokenRequest {
  /** Expo push token string */
  expo_push_token: string;
  /** Device platform */
  platform: DevicePlatform;
  /** Human-readable device name */
  device_name?: string;
}

// ========== PREFERENCE TYPES ==========

/** Per-category notification preference */
export interface NotificationPreferenceItem {
  /** Notification category */
  category: NotificationCategory;
  /** Whether notifications in this category are enabled */
  enabled: boolean;
  /** Granular per-type toggles within the category */
  sub_preferences: Record<string, unknown> | null;
  /** Quiet hours start (HH:MM format) */
  quiet_hours_start: string | null;
  /** Quiet hours end (HH:MM format) */
  quiet_hours_end: string | null;
  /** Timezone for quiet hours calculation */
  timezone: string | null;
  /** Maximum notifications per day for this category */
  max_per_day: number | null;
}

/** Response for GET /api/notifications/preferences */
export interface NotificationPreferencesResponse {
  /** User who owns these preferences */
  user_id: string;
  /** Tenant scope */
  tenant_id: string;
  /** List of per-category preference settings */
  preferences: NotificationPreferenceItem[];
}

/** Request to update notification preferences for a category */
export interface UpdateNotificationPreferenceRequest {
  /** Category to update */
  category: NotificationCategory;
  /** Whether to enable or disable notifications */
  enabled?: boolean;
  /** Granular per-type toggles */
  sub_preferences?: Record<string, unknown>;
  /** Quiet hours start (HH:MM format) */
  quiet_hours_start?: string;
  /** Quiet hours end (HH:MM format) */
  quiet_hours_end?: string;
  /** Timezone for quiet hours */
  timezone?: string;
  /** Maximum notifications per day */
  max_per_day?: number;
}

// ========== ACTION TYPES ==========

/** Type of action a notification button can trigger */
export type NotificationActionType = 'open_screen' | 'quick_reply';

/** An action button attached to a notification */
export interface NotificationAction {
  /** Unique identifier for this action within the notification */
  id: string;
  /** Button label displayed to the user */
  title: string;
  /** Type of action triggered when the button is tapped */
  action_type: NotificationActionType;
}

// ========== NOTIFICATION TYPES ==========

/** A single notification in the feed */
export interface NotificationItem {
  /** Unique notification identifier */
  id: string;
  /** Notification category */
  category: NotificationCategory;
  /** Specific notification type within the category */
  notification_type: string;
  /** Notification title */
  title: string;
  /** Notification body text */
  body: string;
  /** JSON payload for deep-link routing and action data */
  data: Record<string, unknown> | null;
  /** Optional image URL for rich notifications */
  image_url: string | null;
  /** When the notification was read (ISO 8601 or null) */
  read_at: string | null;
  /** When the push was delivered (ISO 8601 or null) */
  delivered_at: string | null;
  /** When the user opened the notification (ISO 8601 or null) */
  opened_at: string | null;
  /** When the notification was created (ISO 8601) */
  created_at: string;
  /** Action buttons attached to this notification */
  actions?: NotificationAction[];
  /** Number of notifications collapsed into this one (1 = standalone, >1 = group) */
  collapsed_count?: number;
  /** IDs of notifications that were collapsed into this group */
  collapsed_ids?: string[];
}

/** Response for GET /api/notifications (feed) */
export interface NotificationFeedResponse {
  /** List of notifications */
  data: NotificationItem[];
  /** Total count of matching notifications */
  total: number;
  /** Count of unread notifications */
  unread_count: number;
}

/** Response for GET /api/notifications/unread-count */
export interface UnreadCountResponse {
  /** Number of unread notifications */
  unread_count: number;
}

/** Response for POST /api/notifications/read-all */
export interface MarkAllReadResponse {
  /** Number of notifications marked as read */
  updated_count: number;
}

/** Query parameters for listing notifications */
export interface ListNotificationsParams {
  /** Maximum number of results (default 20, max 100) */
  limit?: number;
  /** Offset for pagination */
  offset?: number;
  /** Filter by category */
  category?: NotificationCategory;
  /** Only return unread notifications */
  unread_only?: boolean;
}

// ========== NOTIFICATION DOORS (carnet#1860) ==========

/**
 * Where one person is told about one room: Dravr's app (« Ici »), the room's
 * chat app (« Telegram »), or both (« Les deux »). With `both`, a message or a
 * button tap on the chat quiets the app's pushes for that room for 30 minutes,
 * and a check-in answered on the chat does not come back in the app that day.
 */
export type NotificationDoor = 'app' | 'chat' | 'both';

/** Where a message in a room reaches one person right now. */
export interface NotificationDoorReach {
  /** Their phone is pushed. The app's notification list holds the row either way. */
  push: boolean;
  /** They are told on the chat app. */
  chat: boolean;
}

/**
 * Body of `GET`/`PUT /api/notifications/door` (the caller's own room) and
 * `GET`/`PUT /api/groups/:id/notification-door` (a group's room): the
 * caller's door for one room.
 */
export interface MyNotificationDoor {
  /** `personal`, or the group's id. */
  room: string;
  /** The door in force. */
  door: NotificationDoor;
  /** The door the caller chose; null while they never chose and the default is in force. */
  chosen: NotificationDoor | null;
  /** The doors the caller may choose: `app` alone when no chat reaches them. */
  choices: NotificationDoor[];
  /** The room's chat app (`telegram`); null when the room has none. */
  chat_channel: string | null;
  /** Whether the room's chat app reaches the caller. */
  chat_reachable: boolean;
  /** Until when the app stays quiet because the caller is active on the chat (RFC 3339); null when not quiet. */
  app_quiet_until: string | null;
  /** Where a message in the room reaches the caller right now. */
  reach: NotificationDoorReach;
  /**
   * The platforms of the app's devices that receive the caller's pushes
   * (`ios`, `android`); empty when the app door only fills the notification list.
   */
  app_devices: string[];
}

/** Body of `PUT /api/notifications/door` and `PUT /api/groups/:id/notification-door`. */
export interface ChooseNotificationDoorRequest {
  door: NotificationDoor;
}

/** One member's line on a room's info sheet. */
export interface RoomMemberDoor {
  user_id: string;
  /** The member's display name, else their email. */
  display_name: string | null;
  /** `owner`, `admin`, `member`, or `coach` for the group's coach. */
  role: string;
  /** The member's door in force. */
  door: NotificationDoor;
  /**
   * Where the member reads the room: always `app`, plus the chat app
   * (`telegram`) when the room's chat reaches them. The chat shows only what
   * every member of the room may read.
   */
  reads_on: string[];
}

/** Body of `GET /api/groups/:id/notification-doors`: the room's info sheet of doors. */
export interface RoomNotificationDoors {
  group_id: string;
  /** The room's chat app (`telegram`); null when it is connected to none. */
  chat_channel: string | null;
  /** The caller's own door. */
  me: MyNotificationDoor;
  /** Every live member, and the coach, with their door. */
  members: RoomMemberDoor[];
}
