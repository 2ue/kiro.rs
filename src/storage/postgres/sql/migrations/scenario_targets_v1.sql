-- Frozen targets outlive live accounts. Only the snapshot owns their lifetime.
CREATE TABLE scenario_target_policies (
    set_id BIGINT NOT NULL REFERENCES route_sets(set_id) ON DELETE CASCADE,
    target_id BIGINT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    route_mode TEXT NOT NULL CHECK (route_mode IN ('allow_all','allow_list','deny_list')),
    PRIMARY KEY (set_id, target_id),
    UNIQUE (set_id, position)
);

CREATE TABLE scenario_target_rules (
    set_id BIGINT NOT NULL,
    target_id BIGINT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    route_prefix TEXT NOT NULL,
    PRIMARY KEY (set_id, target_id, position),
    FOREIGN KEY (set_id, target_id) REFERENCES scenario_target_policies(set_id, target_id) ON DELETE CASCADE
);
