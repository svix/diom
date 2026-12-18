use std::{
    collections::BTreeMap,
    io::{Read, Seek, Write},
    path::Path,
    time::{Duration, SystemTime},
};

use anyhow::Context;
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use diom_error::CanFailExt;
use diom_operations::FeatureVersion;
use fjall::{Database, Keyspace, Readable};
use fjall_utils::{Databases, SchemaManifest, StorageType};
use serde::{Deserialize, Serialize};
use zip::{ZipArchive, write::SimpleFileOptions};

use crate::core::cluster::ClusterId;

// This file supports serializing a bunch of Fjall keyspaces to a file
// to be sent as a Raft snapshot. In the future, when
// https://github.com/fjall-rs/fjall/issues/52 is done, we should use that to just
// take a backup and then tar it up, but for now we need to actually
// separately serialize the whole thing.
//
// The format is as follows:
//
// - The magic data "DIOM01"
// - A zip snapshot
//
// Inside the zip snapshot is a file called "manifest.json" containing
// the manifest structure below, and then a series of chunk files containing
// sorted rows from each keyspace.
//
// Each chunk is serialized as
//
// [ key length ] [ data length ] [ key ] [ data ]
//
// Where `key length` is a 16-bit big-endian integer, `data length` is a
// 32-bit big-endian integer, and key and data are untransformed bytes.

#[derive(Debug, Serialize, Deserialize)]
struct Chunk {
    num_records: u32,
    name: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct KeyspaceManifest {
    keyspaces: BTreeMap<String, Vec<Chunk>>,
    #[serde(default)]
    keyspace_schemas: SchemaManifest,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    databases: BTreeMap<StorageType, KeyspaceManifest>,
    cluster_id: Option<ClusterId>,
    #[serde(default)]
    feature_version: FeatureVersion,
}

struct KeyspaceSerializer<'a, B: Write + Seek> {
    file: &'a mut zip::ZipWriter<B>,
    dir: String,
    storage_type: StorageType,
    keyspace_name: &'a str,
    current_buffer: Vec<u8>,
    current_index: u32,
    current_count: u32,
    chunk_metadata: Vec<Chunk>,
    total_written: usize,
}

impl<'a, B: Write + Seek> KeyspaceSerializer<'a, B> {
    const MAX_BYTES_PER_CHUNK: usize = 10_000_000;

    fn new(
        file: &'a mut zip::ZipWriter<B>,
        storage_type: StorageType,
        keyspace_name: &'a str,
    ) -> anyhow::Result<Self> {
        let options = SimpleFileOptions::default().unix_permissions(0o755);
        let storage_type_label = match storage_type {
            StorageType::Persistent => "per",
            StorageType::Ephemeral => "eph",
        };
        let dir = format!("{storage_type_label}-{keyspace_name}");
        file.add_directory(&dir, options)?;
        Ok(Self {
            file,
            dir,
            storage_type,
            keyspace_name,
            current_buffer: vec![],
            chunk_metadata: vec![],
            current_index: 0,
            current_count: 0,
            total_written: 0,
        })
    }

    fn flush_current(&mut self) -> anyhow::Result<()> {
        if self.current_buffer.is_empty() {
            return Ok(());
        }
        let name = format!("{}/part{}", self.dir, self.current_index);
        self.current_index += 1;
        self.chunk_metadata.push(Chunk {
            num_records: self.current_count,
            name: name.clone(),
        });
        let options = SimpleFileOptions::default()
            .large_file(true)
            .unix_permissions(0o644);
        self.file.start_file(name, options)?;
        self.file.write_all(&self.current_buffer)?;
        self.current_buffer.clear();
        self.current_count = 0;
        Ok(())
    }

    fn serialize_keyspace<R: Readable>(
        mut self,
        snapshot: &R,
        keyspace: &Keyspace,
    ) -> anyhow::Result<Vec<Chunk>> {
        tracing::debug!(
            storage_type = ?self.storage_type,
            keyspace_name = self.keyspace_name,
            path = %keyspace.path().display(),
            approximate_len = keyspace.approximate_len(),
            "serializing keyspace"
        );
        for guard in snapshot.iter(keyspace) {
            let (k, v) = guard.into_inner()?;
            if self.current_buffer.len() > Self::MAX_BYTES_PER_CHUNK {
                self.flush_current()?;
            }
            self.current_count += 1;
            self.current_buffer.write_u16::<BigEndian>(k.len() as u16)?;
            self.current_buffer.write_u32::<BigEndian>(v.len() as u32)?;
            self.current_buffer.write_all(&k)?;
            self.current_buffer.write_all(&v)?;
            self.total_written += 1;
        }
        self.flush_current()?;
        tracing::trace!(
            keyspace_name = self.keyspace_name,
            total_written = self.total_written,
            "finished serializing keyspace"
        );
        Ok(self.chunk_metadata)
    }
}

const CLEAR_CHUNK_SIZE: usize = 10_000;

fn deserialize_keyspace<R: Read + Seek>(
    z: &mut ZipArchive<R>,
    db: &Database,
    keyspace: &Keyspace,
    chunks: Vec<Chunk>,
    fast_clear: bool,
) -> anyhow::Result<()> {
    tracing::info!(
        name = %keyspace.name(),
        path = %keyspace.path().display(),
        len = keyspace.len()?,
        "clearing and then deserializing keyspace",
    );
    if !keyspace.is_empty()? {
        // `Keyspace::clear` writes a marker to the journal, and opening the database replays it by
        // dropping the whole keyspace, including the rows ingested below, which bypass the
        // journal. A node that restarted before that journal was rotated away lost the snapshot's
        // data. Deleting row by row is slow, but the deletes are replayed before the newer
        // ingested rows. Clearing kv separated keyspaces has its own problem too, fjall issue 277.
        if fast_clear {
            keyspace.clear()?;
        } else {
            while !keyspace.is_empty()? {
                let some_keys = keyspace
                    .iter()
                    .take(CLEAR_CHUNK_SIZE)
                    .map(|k| k.key())
                    .collect::<fjall::Result<Vec<_>>>()?;
                let mut batch = db.batch().durability(Some(fjall::PersistMode::Buffer));
                for key in some_keys {
                    batch.remove(keyspace, key);
                }
                batch.commit()?;
            }
        }
        db.persist(fjall::PersistMode::SyncAll)?;
        tracing::debug!(name = %keyspace.name(), "finished clearing keyspace");
    }
    let mut key_buf = vec![];
    let mut value_buf = vec![];

    for chunk in chunks {
        tracing::trace!(?chunk, "deserializing chunk");
        let mut entry = z.by_name(&chunk.name)?;
        let mut i = keyspace.start_ingestion()?;
        for _ in 0..chunk.num_records {
            let key_len = entry.read_u16::<BigEndian>()?;
            let value_len = entry.read_u32::<BigEndian>()?;
            key_buf.resize(key_len as usize, 0u8);
            entry.read_exact(&mut key_buf)?;
            if value_len > 0 {
                value_buf.resize(value_len as usize, 0u8);
                entry.read_exact(&mut value_buf)?;
            } else {
                value_buf.clear();
            }
            i.write(&key_buf, &value_buf)?;
        }
        i.finish()?;
        db.persist(fjall::PersistMode::Buffer)?;
    }
    tracing::debug!(
        name = %keyspace.name(),
        "finished deserializing keyspace"
    );
    db.persist(fjall::PersistMode::SyncAll)?;
    Ok(())
}

#[tracing::instrument(skip_all)]
pub(crate) fn serialize_to_file<F: Write + Seek>(
    targets: Vec<(StorageType, Database, fjall::Snapshot, Vec<String>)>,
    cluster_id: Option<ClusterId>,
    feature_version: FeatureVersion,
    file: &mut F,
) -> anyhow::Result<()> {
    file.write_all(b"DIOM01")?;

    let mut zip = zip::write::ZipWriter::new(file);

    let mut manifest = Manifest {
        databases: BTreeMap::default(),
        cluster_id,
        feature_version,
    };

    for (db_name, db, snapshot, keyspaces) in targets {
        let mut keyspace_manifests = KeyspaceManifest {
            keyspace_schemas: SchemaManifest::load_from_db(&db)?,
            ..Default::default()
        };
        for keyspace_name in keyspaces {
            tracing::debug!(keyspace = %keyspace_name, "serializing a keyspace");
            let options = keyspace_manifests
                .keyspace_schemas
                .options_for_keyspace(&keyspace_name);
            let keyspace = db.keyspace(&keyspace_name, || options)?;
            let serializer = KeyspaceSerializer::new(&mut zip, db_name, &keyspace_name)?;
            let chunks = serializer.serialize_keyspace(&snapshot, &keyspace)?;
            keyspace_manifests.keyspaces.insert(keyspace_name, chunks);
        }
        manifest.databases.insert(db_name, keyspace_manifests);
    }

    let serialized_manifest = serde_json::to_vec(&manifest)?;

    let options = SimpleFileOptions::default()
        .large_file(false)
        .unix_permissions(0o644);
    zip.start_file("manifest.json", options)?;
    zip.write_all(&serialized_manifest)?;

    Ok(())
}

#[tracing::instrument(skip_all)]
pub(crate) fn load_from_file<F: Read + Seek>(
    dbs: &Databases,
    f: &mut F,
    fast_clear: bool,
) -> anyhow::Result<(Option<ClusterId>, FeatureVersion)> {
    let mut magic = [0u8; 6];
    f.read_exact(&mut magic)?;
    if &magic != b"DIOM01" {
        anyhow::bail!("unhandled snapshot format {magic:?}");
    }

    let mut z = ZipArchive::new(f)?;

    let Ok(manifest) = z.by_name("manifest.json") else {
        anyhow::bail!("no manifest.json in archive");
    };

    let manifest: Manifest = serde_json::from_reader(manifest).context("parsing manifest")?;

    for (backend_db, keyspaces) in manifest.databases {
        tracing::debug!(?backend_db, "deserializing a database");
        let db = dbs.db_for(backend_db);

        for (keyspace_name, chunks) in keyspaces.keyspaces {
            tracing::debug!(
                keyspace_name,
                num_parts = chunks.len(),
                "deserializing a keyspace"
            );
            let options = keyspaces
                .keyspace_schemas
                .options_for_keyspace(&keyspace_name);
            let keyspace = db.keyspace(&keyspace_name, || options)?;
            deserialize_keyspace(&mut z, db, &keyspace, chunks, fast_clear)?;
            db.persist(fjall::PersistMode::SyncAll)?;
        }
    }

    Ok((manifest.cluster_id, manifest.feature_version))
}

#[tracing::instrument(skip_all)]
pub(crate) async fn clear_old_snapshot_tempfiles_from(path: &Path) -> anyhow::Result<()> {
    const CLEAN_UP_AFTER: Duration = Duration::from_secs(86400);

    let mut iterator = tokio::fs::read_dir(path).await?;
    let mut to_delete = Vec::new();
    let threshold = SystemTime::now() - CLEAN_UP_AFTER;
    while let Some(record) = iterator.next_entry().await? {
        if record
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(".tmp"))
        {
            let metadata = match record.metadata().await {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // file was deleted while traversing; ok
                    continue;
                }
                Err(e) => {
                    tracing::warn!(path = %record.path().display(), error=%e, "unable to get metadata for temporary file");
                    continue;
                }
            };
            if let Ok(mtime) = metadata.modified()
                && mtime < threshold
            {
                to_delete.push((record.path(), mtime));
            } else {
                tracing::debug!(path = %record.path().display(), mtime = ?metadata.modified(), "ignoring relatively-new temporary file");
            }
        }
    }

    for (path, mtime) in to_delete {
        tracing::debug!(path = %path.display(), ?mtime, "deleting stale temporary file");
        tokio::fs::remove_file(&path)
            .await
            .can_fail("removing old temporary file");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, io::Cursor};

    use fjall::{Database, KeyspaceCreateOptions, Slice};
    use fjall_utils::{Databases, SchemaManifest, SerializableKeyspaceCreateOptions};
    use maplit::btreeset;

    use super::{ClusterId, load_from_file, serialize_to_file};
    use fjall_utils::StorageType;

    #[test]
    fn test_serialize_to_file_round_trip() -> anyhow::Result<()> {
        let workdir = tempfile::tempdir()?;
        let mut db_path = workdir.path().to_path_buf();
        db_path.push("db/");

        let db = Database::builder(db_path).open()?;
        let ks1 = db.keyspace("keyspace1", KeyspaceCreateOptions::default)?;
        ks1.insert("key1", b"value1")?;
        ks1.insert("key2", b"\x00\x00\x00")?;
        ks1.insert("key3", b"")?;
        let ks2 = db.keyspace("keyspace2", KeyspaceCreateOptions::default)?;
        ks2.insert("key4", b"value4")?;
        db.persist(fjall::PersistMode::SyncAll)?;

        let snapshot = db.snapshot();

        let mut cursor = Cursor::new(vec![]);

        let targets = vec![(
            StorageType::Persistent,
            db,
            snapshot,
            vec!["keyspace1".to_owned(), "keyspace2".to_owned()],
        )];

        let cluster_id = ClusterId::generate();

        serialize_to_file(targets, Some(cluster_id), 7, &mut cursor)?;

        let out = cursor.into_inner();

        assert_eq!(&out[..6], b"DIOM01");

        let mut db2_path = workdir.path().to_path_buf();
        db2_path.push("db_loaded/");
        let db2 = Database::builder(db2_path).open()?;

        let mut db2e_path = workdir.path().to_path_buf();
        db2e_path.push("db_loaded_ephem/");
        let db2e = Database::builder(db2e_path).open()?;

        let databases = Databases::new(db2.clone(), db2e);

        let mut cursor = Cursor::new(out);

        let (found_cluster_id, found_feature_version) =
            load_from_file(&databases, &mut cursor, true)?;
        assert_eq!(found_cluster_id, Some(cluster_id));
        assert_eq!(found_feature_version, 7);

        let found_keyspaces = db2
            .list_keyspace_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        assert_eq!(&found_keyspaces, &["keyspace1", "keyspace2"]);

        let keyspace1 = db2.keyspace("keyspace1", KeyspaceCreateOptions::default)?;
        assert_eq!(
            keyspace1.get("key1")?.as_ref(),
            Some(&Slice::new(b"value1"))
        );
        assert_eq!(
            keyspace1.get("key2")?.as_ref(),
            Some(&Slice::new(b"\x00\x00\x00"))
        );
        assert_eq!(keyspace1.get("key3")?.as_ref(), Some(&Slice::new(b"")));
        assert_eq!(keyspace1.get("key4")?.as_ref(), None);

        let keyspace2 = db2.keyspace("keyspace2", KeyspaceCreateOptions::default)?;
        assert_eq!(
            keyspace2.get("key4")?.as_ref(),
            Some(&Slice::new(b"value4"))
        );

        Ok(())
    }

    /// Installing a snapshot over keyspaces that already hold data must survive a restart, for
    /// keyspaces cleared either way before loading.
    #[test]
    fn snapshot_installed_over_existing_data_survives_reopening() -> anyhow::Result<()> {
        let workdir = tempfile::tempdir()?;
        let create = |db: &Database, name: &str| {
            let options = SerializableKeyspaceCreateOptions::default();
            let options = if name == "separated" {
                options.with_default_kv_separation()
            } else {
                options
            };
            options.create_and_record(db, name)
        };
        let names = ["plain", "separated"];

        let source = Database::builder(workdir.path().join("source")).open()?;
        for name in names {
            let keyspace = create(&source, name)?;
            keyspace.insert("shared", b"new")?;
            keyspace.insert("from-snapshot", b"1")?;
        }
        let mut snapshot = Cursor::new(vec![]);
        let keyspaces = source
            .list_keyspace_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect();
        let targets = vec![(
            StorageType::Persistent,
            source.clone(),
            source.snapshot(),
            keyspaces,
        )];
        serialize_to_file(targets, None, 0, &mut snapshot)?;

        // `fast_clear` is the experimental fast path, which loses data here
        for fast_clear in [false] {
            let path = workdir.path().join(format!("replica-{fast_clear}"));
            {
                let db = Database::builder(&path).open()?;
                for name in names {
                    let keyspace = create(&db, name)?;
                    keyspace.insert("shared", b"old")?;
                    keyspace.insert("stale", b"1")?;
                }
                db.persist(fjall::PersistMode::SyncAll)?;
                let ephemeral = Database::builder(path.join("ephemeral")).open()?;
                snapshot.set_position(0);
                load_from_file(&Databases::new(db, ephemeral), &mut snapshot, fast_clear)?;
            }

            let db = Database::builder(&path).open()?;
            for name in names {
                let keyspace = create(&db, name)?;
                let read = |key: &str| keyspace.get(key).map(|v| v.map(|v| v.to_vec()));
                let what = format!("{name} keyspace with fast_clear={fast_clear}, after reopening");
                assert_eq!(read("stale")?, None, "{what}");
                assert_eq!(read("shared")?, Some(b"new".to_vec()), "{what}");
                assert_eq!(read("from-snapshot")?, Some(b"1".to_vec()), "{what}");
            }
        }
        Ok(())
    }

    #[test]
    fn test_custom_options() -> anyhow::Result<()> {
        let workdir = tempfile::tempdir()?;
        let mut db_path = workdir.path().to_path_buf();
        db_path.push("db/");

        let db = Database::builder(db_path).open()?;
        let ks1 = SerializableKeyspaceCreateOptions::default()
            .with_default_kv_separation()
            .create_and_record(&db, "keyspace1")?;
        assert!(ks1.is_kv_separated());
        ks1.insert("foo", b"bar")?;
        db.persist(fjall::PersistMode::Buffer)?;

        let snapshot = db.snapshot();

        let mut cursor = Cursor::new(vec![]);

        let keyspaces = db
            .list_keyspace_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect();

        let targets = vec![(StorageType::Persistent, db, snapshot, keyspaces)];

        serialize_to_file(targets, None, 0, &mut cursor)?;

        let out = cursor.into_inner();

        let mut db2_path = workdir.path().to_path_buf();
        db2_path.push("db_loaded/");
        let db2 = Database::builder(db2_path).open()?;

        let mut db2e_path = workdir.path().to_path_buf();
        db2e_path.push("db_loaded_ephem/");
        let db2e = Database::builder(db2e_path).open()?;

        let databases = Databases::new(db2.clone(), db2e);

        let mut cursor = Cursor::new(out);

        load_from_file(&databases, &mut cursor, true)?;

        let schemas = SchemaManifest::load_from_db(&db2)?;
        assert!(schemas.contains("keyspace1"));
        assert!(!schemas.contains("_schema"));

        let found_keyspaces = db2
            .list_keyspace_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            found_keyspaces,
            btreeset!["keyspace1".to_owned(), "_schema".to_owned()]
        );

        // even though we initialize it here with ::default, it should already have been
        // initialized as kv-separated in the `load_from_file` call.
        let keyspace1 = db2.keyspace("keyspace1", KeyspaceCreateOptions::default)?;
        assert!(keyspace1.is_kv_separated());
        assert_eq!(keyspace1.get("foo")?.as_ref(), Some(&Slice::new(b"bar")));

        Ok(())
    }

    #[test]
    fn test_serialize_multiple_dbs() -> anyhow::Result<()> {
        let workdir = tempfile::tempdir()?;
        let persistent_db_path = workdir.path().join("persistent");
        let ephemeral_db_path = workdir.path().join("ephemral");

        let persistent = Database::builder(persistent_db_path)
            .temporary(true)
            .open()?;
        let ks1 = persistent.keyspace("keyspace1", KeyspaceCreateOptions::default)?;
        ks1.insert("which", b"persistent")?;
        persistent.persist(fjall::PersistMode::SyncAll)?;

        let ephemeral = Database::builder(ephemeral_db_path)
            .temporary(true)
            .open()?;
        let ks1 = ephemeral.keyspace("keyspace1", KeyspaceCreateOptions::default)?;
        ks1.insert("which", b"ephemeral")?;
        ephemeral.persist(fjall::PersistMode::SyncAll)?;

        let persistent_snapshot = persistent.snapshot();
        let ephemeral_snapshot = ephemeral.snapshot();

        let targets = vec![
            (
                StorageType::Persistent,
                persistent,
                persistent_snapshot,
                vec!["keyspace1".to_owned()],
            ),
            (
                StorageType::Ephemeral,
                ephemeral,
                ephemeral_snapshot,
                vec!["keyspace1".to_owned()],
            ),
        ];

        let mut cursor = Cursor::new(vec![]);
        serialize_to_file(targets, None, 0, &mut cursor)?;

        let out = cursor.into_inner();

        let persistent_load_path = workdir.path().join("persistent_loaded");
        let persistent_load = Database::builder(persistent_load_path).open()?;

        let ephemeral_load_path = workdir.path().join("ephemeral_loaded");
        let ephemeral_load = Database::builder(ephemeral_load_path).open()?;

        let databases = Databases::new(persistent_load, ephemeral_load);

        let mut cursor = Cursor::new(out);

        load_from_file(&databases, &mut cursor, true)?;

        assert_eq!(
            databases
                .persistent
                .keyspace("keyspace1", KeyspaceCreateOptions::default)?
                .get("which")?
                .expect("should be present"),
            b"persistent"
        );
        assert_eq!(
            databases
                .ephemeral
                .keyspace("keyspace1", KeyspaceCreateOptions::default)?
                .get("which")?
                .expect("should be present"),
            b"ephemeral"
        );

        Ok(())
    }
}
