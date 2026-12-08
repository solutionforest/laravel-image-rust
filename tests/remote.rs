//! SSRF tests for the fluent remote source (`Image::from_url`).
//!
//! Every target below is rejected before any network connection is attempted.

use laravel_image::{Error, Image, RemoteSource};

#[tokio::test]
async fn from_url_rejects_ssrf_targets() {
    let targets = [
        "https://127.0.0.1/photo.jpg",
        "https://169.254.169.254/latest/meta-data/iam/security-credentials/",
        "https://[::1]/photo.jpg",
        "https://10.0.0.5/photo.jpg",
        "https://172.16.4.4/photo.jpg",
        "https://192.168.1.10/photo.jpg",
        "https://[fd00::1]/photo.jpg",
        "https://[fe80::1]/photo.jpg",
        "https://[::ffff:127.0.0.1]/photo.jpg",
        "https://[::ffff:169.254.169.254]/photo.jpg",
        "https://[::127.0.0.1]/photo.jpg",
        "https://[64:ff9b::169.254.169.254]/photo.jpg",
        "https://user:pass@images.example.com/photo.jpg",
    ];

    for target in targets {
        match Image::from_url(target).await {
            Ok(_) => panic!("from_url({target}) succeeded, want SSRF rejection"),
            Err(Error::RemoteSource(_)) => {}
            Err(other) => panic!("from_url({target}) error = {other}, want RemoteSource"),
        }
    }
}

#[tokio::test]
async fn from_url_rejects_non_allowlisted_host() {
    let options = RemoteSource {
        allowed_hosts: vec![
            "images.example.com".to_owned(),
            "*.cdn.example.com".to_owned(),
        ],
        ..RemoteSource::default()
    };
    match Image::from_url_with("https://evil.example.net/photo.jpg", &options).await {
        Ok(_) => panic!("non-allowlisted host was accepted"),
        Err(Error::RemoteSource(_)) => {}
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn from_url_requires_https_by_default() {
    match Image::from_url("http://images.example.com/photo.jpg").await {
        Ok(_) => panic!("plaintext http:// was accepted"),
        Err(Error::RemoteSource(_)) => {}
        Err(other) => panic!("unexpected error: {other}"),
    }
}
