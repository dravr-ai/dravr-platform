// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Multi-tenant test setup utilities for SDK integration tests
// ABOUTME: Creates and manages multiple tenant clients for concurrent testing
//
// Licensed under either of Apache License, Version 2.0 or MIT License at your option.
// Copyright (c) 2026 dravr.ai

const { generateTestToken } = require('./token-generator');
const crypto = require('crypto');
const { issueApiKey } = require('./server');
const { firstPartySignIn } = require('../../../scripts/auth/first-party-sign-in');
const { currentLegalAcceptance } = require('./legal-acceptance');

/**
 * Setup multiple MCP clients for multi-tenant testing
 * Creates isolated tenant users with separate JWT tokens
 *
 * @param {number} numTenants - Number of tenant clients to create (default: 2)
 * @param {object} serverConfig - Optional server configuration
 * @returns {Promise<Array>} Array of client objects with {user, token, client}
 */
async function setupMultiTenantClients(numTenants = 2, serverConfig = {}) {
    const fetch = global.fetch || (async (...args) => (await import('node-fetch')).default(...args));
    const serverUrl = serverConfig.serverUrl || `http://localhost:${serverConfig.port || 8081}`;
    const clients = [];

    for (let i = 0; i < numTenants; i++) {
        const email = `tenant${i + 1}-${Date.now()}-${crypto.randomUUID()}@example.com`;
        const password = 'TenantTestPassword123!';

        // Register a real user so it gets its own tenant and a server-issued RS256
        // token. Fake/HS256 tokens (generateTestToken) are rejected by /mcp with 401
        // post-RFC-9728 — they only ever "worked" via the removed public-tools fallback.
        // AUTO_APPROVE_USERS makes the registered user Active so the token authenticates.
        const registered = await fetch(`${serverUrl}/api/auth/register`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                email,
                password,
                display_name: `Tenant ${i + 1}`,
                legal_acceptance: await currentLegalAcceptance(serverUrl),
            }),
        });
        if (!registered.ok) {
            throw new Error(`Tenant ${i + 1} not registered (${registered.status}): ${await registered.text()}`);
        }

        // Signs in as the mobile app does: hosted login page, authorization
        // code, PKCE (the password grant is gone, carnet#787).
        const tokenData = await firstPartySignIn({ baseUrl: serverUrl, email, password });
        // /mcp refuses the session token itself (carnet#768): each tenant's
        // client presents the API key its athlete issued from that session.
        const apiKey = await issueApiKey(serverUrl, tokenData.access_token);

        clients.push({
            tenantId: i + 1,
            userId: tokenData.user_id || email,
            email,
            token: apiKey,
            tokenData,
            serverUrl,
        });
    }

    return clients;
}

/**
 * Create tenant via Rust server HTTP endpoint
 * This simulates creating a tenant through the server's admin API
 *
 * @param {string} serverUrl - Base server URL (e.g., http://localhost:8081)
 * @param {string} email - Tenant email address
 * @param {string} adminToken - Admin authentication token
 * @returns {Promise<{user, token}>} User object and JWT token
 */
async function createTenantViaRustBridge(serverUrl, email, adminToken) {
    // Use native fetch (Node 18+) or dynamic import for node-fetch
    const fetch = global.fetch || (async (...args) => {
        const nodeFetch = await import('node-fetch');
        return nodeFetch.default(...args);
    });

    try {
        // Create user via admin endpoint
        const response = await fetch(`${serverUrl}/admin/users`, {
            method: 'POST',
            headers: {
                'Content-Type': 'application/json',
                'Authorization': `Bearer ${adminToken}`,
            },
            body: JSON.stringify({
                email,
                name: `Test Tenant ${email}`,
                password: 'TestPassword123!',
                auto_approve: true,
            }),
        });

        if (!response.ok) {
            const errorText = await response.text();
            throw new Error(`Failed to create tenant: ${response.status} - ${errorText}`);
        }

        const user = await response.json();

        // Generate token for the new user
        const tokenData = generateTestToken(user.id, user.email, 3600);

        return {
            user,
            token: tokenData.access_token,
            tokenData,
        };
    } catch (error) {
        throw new Error(`Failed to create tenant via Rust bridge: ${error.message}`);
    }
}

/**
 * Cleanup tenant clients
 * Ensures all resources are properly released
 *
 * @param {Array} clients - Array of client objects from setupMultiTenantClients
 */
async function cleanupMultiTenantClients(clients) {
    for (const client of clients) {
        // Close any open connections
        if (client.connection && typeof client.connection.close === 'function') {
            try {
                await client.connection.close();
            } catch (error) {
                // Ignore cleanup errors
                console.warn(`Warning: Failed to close connection for ${client.email}:`, error.message);
            }
        }

        // Kill any spawned processes
        if (client.process && typeof client.process.kill === 'function') {
            try {
                client.process.kill('SIGTERM');
            } catch (error) {
                // Ignore cleanup errors
                console.warn(`Warning: Failed to kill process for ${client.email}:`, error.message);
            }
        }
    }
}

/**
 * Verify tenant isolation
 * Validates that tenant A cannot access tenant B's resources
 *
 * @param {object} tenantA - First tenant client
 * @param {object} tenantB - Second tenant client
 * @param {string} resourceId - Resource ID to test access control
 * @param {string} serverUrl - Server URL
 * @returns {Promise<boolean>} True if isolation is properly enforced
 */
async function verifyTenantIsolation(tenantA, tenantB, resourceId, serverUrl) {
    const fetch = global.fetch || (async (...args) => {
        const nodeFetch = await import('node-fetch');
        return nodeFetch.default(...args);
    });

    try {
        // Tenant B tries to access Tenant A's resource
        const response = await fetch(`${serverUrl}/api/resources/${resourceId}`, {
            method: 'GET',
            headers: {
                'Authorization': `Bearer ${tenantB.token}`,
            },
        });

        // Should receive 403 Forbidden or 404 Not Found
        if (response.status === 403 || response.status === 404) {
            return true; // Isolation enforced
        }

        if (response.ok) {
            // Tenant B was able to access Tenant A's resource - BAD!
            console.error('SECURITY VIOLATION: Tenant isolation failed!');
            return false;
        }

        // Other error - unclear
        console.warn(`Unexpected response status: ${response.status}`);
        return false;
    } catch (error) {
        throw new Error(`Failed to verify tenant isolation: ${error.message}`);
    }
}

module.exports = {
    setupMultiTenantClients,
    createTenantViaRustBridge,
    cleanupMultiTenantClients,
    verifyTenantIsolation,
};
