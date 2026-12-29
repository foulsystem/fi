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
    session (id) {
        id -> BigInt,
        uuid -> Text,
        project -> BigInt,
        origin -> Text,
        fi_version -> Nullable<Text>,
        cwd -> Text,
        created_at -> BigInt,
        last_active_at -> BigInt,
        system -> Text,
        tools -> Text,
        head -> Nullable<BigInt>,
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

diesel::allow_tables_to_appear_in_same_query!(project, project_location, session, entry);
