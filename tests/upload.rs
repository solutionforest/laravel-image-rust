//! `Image::from_upload` decodes a Laravel HTTP upload, matching Go's `FromUpload`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use laravel::Application;
use laravel::http::UploadedFile;
use laravel::http::client::Attachment;
use laravel::prelude::*;
use laravel::testing::prelude::*;

#[laravel::input]
#[validate(anyone)]
struct UploadProbe {
    #[validate(required, image)]
    image: UploadedFile,
}

async fn probe(Valid(form): Valid<UploadProbe>) -> laravel::Result<String> {
    let img = laravel_image::Image::from_upload(&form.image).await?;
    Ok(format!("{}x{}", img.width(), img.height()))
}

#[tokio::test]
async fn from_upload_decodes_a_multipart_image() {
    let app = Application::configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.post("/upload-probe", probe);
            });
        })
        .create();
    app.boot().await.expect("boot app");

    let res = app
        .post("/upload-probe")
        .attach("image", Attachment::fake_image("avatar.png", 37, 21))
        .await;
    res.assert_ok();
    assert_eq!(res.text(), "37x21");
}
