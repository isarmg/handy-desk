CREATE TABLE manager_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    manager_id TEXT NOT NULL UNIQUE CHECK(length(manager_id) = 36)
);
CREATE TABLE devices (
    device_id TEXT PRIMARY KEY CHECK(length(device_id) = 36),
    name TEXT NOT NULL CHECK(length(trim(name)) BETWEEN 1 AND 32),
    role TEXT NOT NULL CHECK(role IN ('controller','controlled')),
    backend TEXT NOT NULL DEFAULT 'rustdesk' CHECK(backend IN ('rustdesk','one_kvm')),
    desktop_controller_id TEXT UNIQUE REFERENCES devices(device_id) ON DELETE CASCADE
        CHECK(desktop_controller_id IS NULL OR (
            desktop_controller_id != device_id AND role = 'controlled' AND backend = 'rustdesk'
        )),
    installation_id TEXT UNIQUE CHECK(installation_id IS NULL OR length(installation_id) = 36),
    credential_hash BLOB UNIQUE CHECK(credential_hash IS NULL OR length(credential_hash) = 32),
    enrollment_hash BLOB UNIQUE CHECK(enrollment_hash IS NULL OR length(enrollment_hash) = 32),
    authorization_code_enc TEXT NOT NULL CHECK(length(authorization_code_enc) BETWEEN 80 AND 1024),
    revoked_at_micros INTEGER,
    session_id TEXT,
    last_seen_at_micros INTEGER,
    health_at_micros INTEGER,
    capabilities_json TEXT,
    diagnostics_json TEXT,
    addresses_json TEXT,
    addresses_at_micros INTEGER,
    created_at_micros INTEGER NOT NULL,
    updated_at_micros INTEGER NOT NULL
);
CREATE TRIGGER devices_role_immutable BEFORE UPDATE OF role ON devices
WHEN NEW.role != OLD.role BEGIN
    SELECT RAISE(ABORT, 'instance role is immutable');
END;
CREATE TRIGGER devices_backend_immutable BEFORE UPDATE OF backend ON devices
WHEN NEW.backend != OLD.backend BEGIN
    SELECT RAISE(ABORT, 'instance backend is immutable');
END;
CREATE TABLE device_access (
    controller_id TEXT NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    controlled_id TEXT NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    PRIMARY KEY(controller_id, controlled_id),
    CHECK(controller_id != controlled_id)
);
CREATE INDEX device_access_controlled_idx ON device_access(controlled_id, controller_id);
CREATE TRIGGER device_access_roles BEFORE INSERT ON device_access BEGIN
    SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM devices WHERE device_id=NEW.controller_id AND role='controller')
        OR NOT EXISTS(SELECT 1 FROM devices WHERE device_id=NEW.controlled_id AND role='controlled')
        THEN RAISE(ABORT, 'access requires controller and controlled roles') END;
END;
CREATE TRIGGER device_access_immutable BEFORE UPDATE ON device_access BEGIN
    SELECT RAISE(ABORT, 'replace access using delete and insert');
END;
CREATE TABLE accounts (
    account_id TEXT PRIMARY KEY CHECK(length(account_id) = 36),
    username TEXT NOT NULL UNIQUE CHECK (
        length(username) BETWEEN 3 AND 64
        AND length(CAST(username AS BLOB)) = length(username)
        AND username NOT GLOB '*[^a-z0-9.@]*'
        AND username GLOB '[a-z0-9]*@[a-z0-9]*.[a-z0-9]*'
        AND substr(username, -1, 1) GLOB '[a-z0-9]'
        AND instr(substr(username, instr(username, '@') + 1), '@') = 0
        AND instr(username, '.@') = 0
        AND instr(username, '..') = 0
    ),
    password_hash TEXT NOT NULL,
    created_at_micros INTEGER NOT NULL
);
CREATE TABLE account_sessions (
    token_hash BLOB PRIMARY KEY CHECK(length(token_hash) = 32),
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    created_at_micros INTEGER NOT NULL,
    expires_at_micros INTEGER NOT NULL CHECK(expires_at_micros > created_at_micros)
);
CREATE INDEX account_sessions_account_idx ON account_sessions(account_id, created_at_micros);
CREATE INDEX account_sessions_expiry_idx ON account_sessions(expires_at_micros);
CREATE TABLE account_devices (
    device_id TEXT PRIMARY KEY REFERENCES devices(device_id) ON DELETE CASCADE,
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    installation_id TEXT NOT NULL CHECK(length(installation_id) = 36),
    UNIQUE(account_id, installation_id)
);
CREATE INDEX account_devices_account_idx ON account_devices(account_id, device_id);
CREATE TABLE desktop_host_activations (
    controller_id TEXT PRIMARY KEY REFERENCES account_devices(device_id) ON DELETE CASCADE,
    controller_credential_hash BLOB NOT NULL CHECK(length(controller_credential_hash) = 32),
    ticket_hash BLOB NOT NULL UNIQUE CHECK(length(ticket_hash) = 32),
    host_installation_id TEXT NOT NULL CHECK(length(host_installation_id) = 36),
    host_credential_hash BLOB NOT NULL CHECK(length(host_credential_hash) = 32),
    expires_at_micros INTEGER NOT NULL,
    consumed INTEGER NOT NULL DEFAULT 0 CHECK(consumed IN (0, 1))
);
CREATE TABLE account_device_grants (
    device_id TEXT NOT NULL REFERENCES account_devices(device_id) ON DELETE CASCADE,
    recipient_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    PRIMARY KEY(device_id, recipient_id)
);
CREATE INDEX account_device_grants_recipient_idx ON account_device_grants(recipient_id, device_id);
CREATE TABLE client_observations (
    operation_id TEXT PRIMARY KEY REFERENCES _common_operations(operation_id),
    report_json TEXT NOT NULL,
    observed_at_micros INTEGER NOT NULL
);
CREATE TABLE audit_logs (
    audit_id INTEGER PRIMARY KEY AUTOINCREMENT,
    action TEXT NOT NULL CHECK(length(action) BETWEEN 1 AND 128),
    target TEXT NOT NULL CHECK(length(target) BETWEEN 1 AND 255),
    detail TEXT,
    actor TEXT NOT NULL CHECK(length(actor) BETWEEN 1 AND 128),
    created_at_micros INTEGER NOT NULL,
    outbox_id TEXT UNIQUE
);
CREATE INDEX audit_logs_created_at_idx ON audit_logs(created_at_micros DESC);
