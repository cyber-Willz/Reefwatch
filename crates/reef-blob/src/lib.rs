//! Object storage over the S3 API. Built for RustFS but works with any S3-compatible server.
use reef_store::{BlobInfo, Blobs, StoreError};
use s3::creds::Credentials;
use s3::{Bucket, BucketConfiguration, Region};
use std::time::Duration;

#[derive(Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    /// Create the bucket if it does not exist (otherwise a missing bucket is an error).
    pub create_bucket: bool,
}

pub struct S3Blobs {
    rt: tokio::runtime::Runtime,
    bucket: Box<Bucket>,
    endpoint: String,
}

fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError::Db(format!("object storage: {e}"))
}

impl S3Blobs {
    pub fn connect(cfg: S3Config) -> Result<S3Blobs, StoreError> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("reef-s3").enable_all().build().map_err(|e| StoreError::Io(e.to_string()))?;
        let creds = Credentials::new(Some(&cfg.access_key), Some(&cfg.secret_key), None, None, None).map_err(err)?;
        let region = Region::Custom { region: cfg.region.clone(), endpoint: cfg.endpoint.clone() };
        let mut bucket = Bucket::new(&cfg.bucket, region.clone(), creds.clone()).map_err(err)?.with_path_style();
        bucket.set_request_timeout(Some(Duration::from_secs(30)));
        let exists = rt.block_on(bucket.list(String::new(), None)).is_ok();
        if !exists {
            if !cfg.create_bucket {
                return Err(err(format!("bucket '{}' is not reachable at {} (check endpoint, keys and bucket name)", cfg.bucket, cfg.endpoint)));
            }
            // us-east-1 is S3's default location: servers (AWS included) reject an explicit constraint for it, and
            // rust-s3 sends one for custom endpoints unless told not to.
            if cfg.region == "us-east-1" {
                std::env::set_var("RUST_S3_SKIP_LOCATION_CONSTRAINT", "1");
            }
            rt.block_on(Bucket::create_with_path_style(&cfg.bucket, region, creds, BucketConfiguration::default())).map_err(|e| err(format!("cannot create bucket '{}' at {}: {e}", cfg.bucket, cfg.endpoint)))?;
        }
        Ok(S3Blobs { rt, bucket, endpoint: cfg.endpoint })
    }
}

impl Blobs for S3Blobs {
    fn put(&self, key: &str, bytes: &[u8], content_type: &str) -> Result<(), StoreError> {
        let r = self.rt.block_on(self.bucket.put_object_with_content_type(key, bytes, content_type)).map_err(err)?;
        if !(200..300).contains(&r.status_code()) {
            return Err(err(format!("put {key}: HTTP {}", r.status_code())));
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match self.rt.block_on(self.bucket.get_object(key)) {
            Ok(r) if r.status_code() == 200 => Ok(Some(r.bytes().to_vec())),
            Ok(r) if r.status_code() == 404 => Ok(None),
            Ok(r) => Err(err(format!("get {key}: HTTP {}", r.status_code()))),
            Err(s3::error::S3Error::HttpFailWithBody(404, _)) => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    fn list(&self, prefix: &str, limit: usize) -> Result<Vec<BlobInfo>, StoreError> {
        let pages = self.rt.block_on(self.bucket.list(prefix.to_string(), None)).map_err(err)?;
        Ok(pages.into_iter().flat_map(|p| p.contents).take(limit).map(|o| BlobInfo { key: o.key, size: o.size }).collect())
    }

    fn describe(&self) -> String {
        format!("S3 bucket '{}' at {}", self.bucket.name(), self.endpoint)
    }
}
