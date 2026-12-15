use super::{
    Client, ClientError, Method, Request, Response, Scope, Scoped, WriteError, http, next_revision,
};
use crate::{
    ArticleImages, ImageContentType, ImageDescription, ImageHttp, ImageVariant, OwnerError,
    ValidationError, article_path,
};
use serde::Serialize;
use std::num::NonZeroUsize;
use uuid::Uuid;

#[derive(Serialize)]
struct Revision {
    expected_images_revision: u32,
}

impl<T, E> Client<T>
where
    T: FnMut(Scope, Request) -> Result<Response, E>,
{
    pub fn images(&mut self, article: Uuid) -> Result<Scoped<ArticleImages>, ClientError<E>> {
        let images: ArticleImages = self.read(
            Method::Get,
            format!("{}/images", article_path(article)),
            None::<&()>,
            None,
        )?;
        if images.article_id != article || images.created_image_id.is_some() {
            return Err(ClientError::InvalidResponse);
        }
        Ok(self.scoped(images))
    }

    pub fn image_bytes(
        &mut self,
        article: Uuid,
        image: Uuid,
        variant: ImageVariant,
        max_bytes: NonZeroUsize,
    ) -> Result<Vec<u8>, ClientError<E>> {
        if !self.image_http {
            return Err(ClientError::ImageHttpUnsupported);
        }
        let path = format!(
            "{}/images/{image}/{}",
            article_path(article),
            variant.suffix()
        );
        let http = http::Request::encode(Method::Get, path, None::<&()>)
            .map_err(|_| ClientError::Encode)?;
        let response = self
            .exchange(
                Request {
                    http,
                    opt_in_header: None,
                    additional_opt_in_headers: &[],
                    image_http: Some(ImageHttp::Download { variant, max_bytes }),
                },
                200,
            )
            .map_err(|error| match error {
                ClientError::Owner(OwnerError::UnexpectedStatus(502)) => {
                    ClientError::Owner(OwnerError::InvalidImageContent)
                }
                error => error,
            })?;
        if response.body.is_empty() || response.body.len() > max_bytes.get() {
            return Err(ClientError::InvalidResponse);
        }
        Ok(response.body)
    }

    pub fn upload_image(
        &mut self,
        current: &Scoped<ArticleImages>,
        description: &ImageDescription,
        primary: bool,
        content_type: ImageContentType,
        bytes: Vec<u8>,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        self.check_scope(current.scope())
            .map_err(WriteError::NotSent)?;
        if bytes.is_empty() || bytes.len() > current.storage.max_image_bytes {
            return Err(WriteError::NotSent(ClientError::InvalidRequest(
                ValidationError::ImageSize,
            )));
        }
        #[derive(Serialize)]
        struct Upload<'a> {
            expected_images_revision: u32,
            alt_text: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            description: Option<&'a str>,
            primary: bool,
        }
        // Encode query parameters independently of the raw POST body.
        let http = self.image_request(
            format!("{}/images", article_path(current.article_id)),
            &Upload {
                expected_images_revision: current.images_revision,
                alt_text: &description.alt_text,
                description: description.description.as_deref(),
                primary,
            },
            ImageHttp::Upload {
                content_type,
                bytes,
            },
        )?;
        self.write_images(current, http, 201)
    }

    pub fn describe_image(
        &mut self,
        current: &Scoped<ArticleImages>,
        image: Uuid,
        description: &ImageDescription,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        #[derive(Serialize)]
        struct Describe<'a> {
            expected_images_revision: u32,
            #[serde(flatten)]
            description: &'a ImageDescription,
        }
        self.write_image_json(
            current,
            Method::Put,
            &format!("/images/{image}"),
            &Describe {
                expected_images_revision: current.images_revision,
                description,
            },
        )
    }

    pub fn reorder_images(
        &mut self,
        current: &Scoped<ArticleImages>,
        image_ids: &[Uuid],
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        #[derive(Serialize)]
        struct Reorder<'a> {
            expected_images_revision: u32,
            image_ids: &'a [Uuid],
        }
        let updated = self.write_image_json(
            current,
            Method::Post,
            "/images:reorder",
            &Reorder {
                expected_images_revision: current.images_revision,
                image_ids,
            },
        )?;
        if !updated
            .items
            .iter()
            .map(|item| item.id)
            .eq(image_ids.iter().copied())
        {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    pub fn make_image_primary(
        &mut self,
        current: &Scoped<ArticleImages>,
        image: Uuid,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        let updated = self.write_image_json(
            current,
            Method::Post,
            &format!("/images/{image}/make-primary"),
            &Revision {
                expected_images_revision: current.images_revision,
            },
        )?;
        if updated.primary_image_id != Some(image) {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    pub fn remove_image(
        &mut self,
        current: &Scoped<ArticleImages>,
        image: Uuid,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        let request = self.image_request(
            format!("{}/images/{image}", article_path(current.article_id)),
            &Revision {
                expected_images_revision: current.images_revision,
            },
            ImageHttp::Delete,
        )?;
        let updated = self.write_images(current, request, 200)?;
        if updated.items.iter().any(|item| item.id == image) {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    fn image_request(
        &self,
        path: String,
        query: &impl Serialize,
        image_http: ImageHttp,
    ) -> Result<Request, WriteError<E>> {
        if !self.image_http {
            return Err(WriteError::NotSent(ClientError::ImageHttpUnsupported));
        }
        let mut http = http::Request::encode(Method::Get, path, Some(query))
            .map_err(|_| WriteError::NotSent(ClientError::Encode))?;
        if matches!(image_http, ImageHttp::Upload { .. }) {
            http.method = Method::Post;
        }
        Ok(Request {
            http,
            opt_in_header: None,
            additional_opt_in_headers: &[],
            image_http: Some(image_http),
        })
    }

    fn write_image_json(
        &mut self,
        current: &Scoped<ArticleImages>,
        method: Method,
        suffix: &str,
        body: &impl Serialize,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        let path = format!("{}{suffix}", article_path(current.article_id));
        let http = http::Request::encode(method, path, Some(body))
            .map_err(|_| WriteError::NotSent(ClientError::Encode))?;
        self.write_images(
            current,
            Request {
                http,
                opt_in_header: None,
                additional_opt_in_headers: &[],
                image_http: None,
            },
            200,
        )
    }

    fn write_images(
        &mut self,
        current: &Scoped<ArticleImages>,
        request: Request,
        status: u16,
    ) -> Result<Scoped<ArticleImages>, WriteError<E>> {
        self.check_scope(current.scope())
            .map_err(WriteError::NotSent)?;
        let next = next_revision(current.images_revision)?;
        let invalid = || WriteError::Uncertain(ClientError::InvalidResponse);
        let updated: ArticleImages = self
            .send_write(request, status)?
            .decode()
            .map_err(|_| invalid())?;
        if updated.article_id != current.article_id
            || updated.images_revision != next
            || updated.primary_image_id != updated.items.first().map(|item| item.id)
            || (status == 201) != updated.created_image_id.is_some()
            || updated.created_image_id.is_some_and(|id| {
                !updated.items.iter().any(|item| item.id == id)
                    || current.items.iter().any(|item| item.id == id)
            })
        {
            return Err(invalid());
        }
        Ok(self.scoped(updated))
    }
}
