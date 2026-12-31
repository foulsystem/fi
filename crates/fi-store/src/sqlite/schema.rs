// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The columns of the last version that Diesel checks the queries against.

diesel::table! {
    project (id) {
        id -> BigInt,
        name -> Text,
        created_at -> BigInt,
    }
}

diesel::table! {
    project_location (kind, value) {
        kind -> Text,
        value -> Text,
        project -> BigInt,
        first_seen -> BigInt,
        last_seen -> BigInt,
    }
}

diesel::table! {
    project_tag (project, kind, value) {
        project -> BigInt,
        kind -> Text,
        value -> Text,
    }
}

diesel::table! {
    machine (id) {
        id -> BigInt,
        uid -> Text,
        name -> Text,
        os -> Text,
        arch -> Text,
        first_seen -> BigInt,
        last_seen -> BigInt,
    }
}

diesel::table! {
    session (id) {
        id -> BigInt,
        uuid -> Text,
        project -> BigInt,
        parent -> Nullable<BigInt>,
        origin -> Text,
        imported_id -> Nullable<Text>,
        fi_version -> Nullable<Text>,
        cwd -> Text,
        title -> Nullable<Text>,
        created_at -> BigInt,
        last_active_at -> BigInt,
        system -> Text,
        tools -> Text,
        head -> Nullable<BigInt>,
        machine -> Nullable<BigInt>,
        called_by -> Nullable<BigInt>,
    }
}

diesel::table! {
    entry (id) {
        id -> BigInt,
        session -> BigInt,
        parent -> Nullable<BigInt>,
        created_at -> BigInt,
        kind -> Text,
        body -> Text,
        message_tokens -> Nullable<BigInt>,
        git_commit -> Nullable<BigInt>,
        git_branch -> Nullable<Text>,
        git_dirty -> Nullable<Bool>,
    }
}

diesel::table! {
    request (id) {
        id -> BigInt,
        session -> BigInt,
        entry -> Nullable<BigInt>,
        purpose -> Text,
        provider -> Text,
        subscription -> Bool,
        model -> Text,
        answered_by -> Nullable<Text>,
        effort -> Nullable<Text>,
        started_at -> BigInt,
        first_token_ms -> Nullable<BigInt>,
        duration_ms -> Nullable<BigInt>,
        stop -> Nullable<Text>,
        error -> Nullable<Text>,
        request_id -> Nullable<Text>,
        input -> Nullable<BigInt>,
        output -> Nullable<BigInt>,
        thinking -> Nullable<BigInt>,
        cache_read -> Nullable<BigInt>,
        cache_write_5m -> Nullable<BigInt>,
        cache_write_1h -> Nullable<BigInt>,
        cache_miss -> Nullable<Text>,
        cache_miss_tokens -> Nullable<BigInt>,
        reported_cost -> Nullable<BigInt>,
        fi_version -> Nullable<Text>,
        fi_commit -> Nullable<Text>,
        quota_5h -> Nullable<BigInt>,
        quota_7d -> Nullable<BigInt>,
        fast -> Bool,
    }
}

diesel::table! {
    tool_call (id) {
        id -> BigInt,
        session -> BigInt,
        entry -> BigInt,
        call -> Text,
        tool -> Text,
        started_at -> BigInt,
        duration_ms -> Nullable<BigInt>,
        failed -> Bool,
        output_bytes -> BigInt,
        lines_added -> Nullable<BigInt>,
        lines_removed -> Nullable<BigInt>,
    }
}

diesel::table! {
    model (provider, id) {
        provider -> Text,
        id -> Text,
        name -> Text,
        context_window -> Nullable<BigInt>,
        max_output -> Nullable<BigInt>,
        released_at -> Nullable<BigInt>,
        retires_at -> Nullable<BigInt>,
        details -> Text,
        fetched_at -> BigInt,
    }
}

diesel::allow_tables_to_appear_in_same_query!(project, project_location, session, entry);
