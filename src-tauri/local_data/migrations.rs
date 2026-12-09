use sqlx::migrate::{Migration as SqlxMigration, MigrationType, Migrator};
use sqlx::{SqlSafeStr, SqlitePool};

use super::StartupError;

#[derive(Clone, Copy, Debug)]
pub enum MigrationKind {
    Up,
}
#[derive(Clone, Debug)]
pub struct Migration {
    pub version: i64,
    pub description: &'static str,
    pub sql: &'static str,
    pub kind: MigrationKind,
}

pub async fn apply(pool: &SqlitePool) -> Result<(), StartupError> {
    let migrations = crate::migrations()
        .into_iter()
        .map(|migration| {
            let kind = match migration.kind {
                MigrationKind::Up => MigrationType::ReversibleUp,
            };
            SqlxMigration::new(
                migration.version,
                migration.description.into(),
                kind,
                migration.sql.into_sql_str(),
                false,
            )
        })
        .collect();
    Migrator::with_migrations(migrations)
        .run(pool)
        .await
        .map_err(|_| StartupError::Migration)
}
