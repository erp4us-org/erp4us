use super::{
    Client, ClientError, Method, Request, Response, Scope, Scoped, WriteError, next_revision,
};
use crate::{
    ArticleSubstitution, ArticleSubstitutions, SubstitutionChange, SubstitutionQuery, article_path,
};
use serde::Serialize;
use uuid::Uuid;

impl Scoped<ArticleSubstitutions> {
    /// Select a directed relation from this read for a revision-checked edit.
    pub fn substitution(&self, relation_id: Uuid) -> Option<Scoped<ArticleSubstitution>> {
        let value = self
            .replaced_by
            .iter()
            .chain(&self.replaces)
            .map(|entry| &entry.substitution)
            .find(|relation| relation.id == relation_id)?
            .clone();
        Some(Scoped {
            scope: self.scope(),
            value,
        })
    }
}

impl<T, E> Client<T>
where
    T: FnMut(Scope, Request) -> Result<Response, E>,
{
    pub fn substitutions(
        &mut self,
        article: Uuid,
        query: SubstitutionQuery,
    ) -> Result<Scoped<ArticleSubstitutions>, ClientError<E>> {
        let result: ArticleSubstitutions = self.read(
            Method::Get,
            format!("{}/substitutions", article_path(article)),
            Some(&query),
            None,
        )?;
        let valid = |relation: &ArticleSubstitution, replaced, replacement| {
            relation.revision != 0
                && relation.replaced_article_id == replaced
                && relation.replacement_article_id == replacement
        };
        if result.article_id != article
            || result
                .replaced_by
                .iter()
                .any(|entry| !valid(&entry.substitution, article, entry.article.id))
            || result
                .replaces
                .iter()
                .any(|entry| !valid(&entry.substitution, entry.article.id, article))
        {
            return Err(ClientError::InvalidResponse);
        }
        Ok(self.scoped(result))
    }

    /// Create a directional relation with `expected_revision: 0`.
    pub fn create_substitution(
        &mut self,
        replaced: Uuid,
        replacement: Uuid,
        change: &SubstitutionChange,
    ) -> Result<Scoped<ArticleSubstitution>, WriteError<E>> {
        self.put_substitution(replaced, replacement, 0, change)
    }

    /// Revise or withdraw the exact relation. No reverse link is written.
    pub fn revise_substitution(
        &mut self,
        current: &Scoped<ArticleSubstitution>,
        change: &SubstitutionChange,
    ) -> Result<Scoped<ArticleSubstitution>, WriteError<E>> {
        self.check_scope(current.scope())
            .map_err(WriteError::NotSent)?;
        let updated = self.put_substitution(
            current.replaced_article_id,
            current.replacement_article_id,
            current.revision,
            change,
        )?;
        if updated.id != current.id {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    fn put_substitution(
        &mut self,
        replaced: Uuid,
        replacement: Uuid,
        expected_revision: u32,
        change: &SubstitutionChange,
    ) -> Result<Scoped<ArticleSubstitution>, WriteError<E>> {
        let next = next_revision(expected_revision)?;
        #[derive(Serialize)]
        struct Command<'a> {
            expected_revision: u32,
            #[serde(flatten)]
            change: &'a SubstitutionChange,
        }
        let updated: ArticleSubstitution = self.write_json(
            Method::Put,
            format!("{}/substitutions/{replacement}", article_path(replaced)),
            &Command {
                expected_revision,
                change,
            },
            if expected_revision == 0 { 201 } else { 200 },
        )?;
        if updated.replaced_article_id != replaced
            || updated.replacement_article_id != replacement
            || updated.revision != next
            || updated.status != change.status
            || updated.preferred != change.preferred
        {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(self.scoped(updated))
    }
}
