//! The tables of the last version, as Diesel checks the queries against them.

diesel::table! {
    session (id) {
        id -> BigInt,
        cwd -> Text,
        created_at -> BigInt,
        system -> Text,
        tools -> Text,
        head -> Nullable<BigInt>,
        uuid -> Text,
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
    }
}

diesel::allow_tables_to_appear_in_same_query!(session, entry);
