use super::{
    Client, ClientError, Method, Page, Request, Response, Scope, Scoped, WriteError, next_revision,
};
use crate::{
    ArticleManagement, LifecycleChange, ManagementHistory, ManagementHistoryRequest, PolicyChange,
    article_path,
};
use serde::Serialize;
use uuid::Uuid;

impl<T, E> Client<T>
where
    T: FnMut(Scope, Request) -> Result<Response, E>,
{
    pub fn management(&mut self, id: Uuid) -> Result<Scoped<ArticleManagement>, ClientError<E>> {
        let facts: ArticleManagement = self.read(
            Method::Get,
            format!("{}/management", article_path(id)),
            None::<&()>,
            None,
        )?;
        if facts.article_id != id || facts.article_revision == 0 {
            return Err(ClientError::InvalidResponse);
        }
        Ok(self.scoped(facts))
    }

    pub fn management_history(
        &mut self,
        request: &ManagementHistoryRequest,
    ) -> Result<Page<ManagementHistory, ManagementHistoryRequest>, ClientError<E>> {
        self.check_continuation(request.continuation)?;
        let page = self.read(
            Method::Get,
            format!("{}/management-history", article_path(request.article_id)),
            Some(request),
            None,
        )?;
        self.page(
            page,
            |page| request.next(page),
            |next| &mut next.continuation,
        )
    }

    pub fn change_lifecycle(
        &mut self,
        current: &Scoped<ArticleManagement>,
        change: &LifecycleChange,
    ) -> Result<Scoped<ArticleManagement>, WriteError<E>> {
        let updated = self.write_management(current, "change-lifecycle", change)?;
        if updated.facts.lifecycle != change.lifecycle {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    pub fn set_policy(
        &mut self,
        current: &Scoped<ArticleManagement>,
        change: &PolicyChange,
    ) -> Result<Scoped<ArticleManagement>, WriteError<E>> {
        let updated = self.write_management(current, "set-policy", change)?;
        if updated.facts.standard_kind != change.standard_kind
            || updated.facts.preferred != change.preferred
        {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(updated)
    }

    fn write_management(
        &mut self,
        current: &Scoped<ArticleManagement>,
        operation: &str,
        change: &impl Serialize,
    ) -> Result<Scoped<ArticleManagement>, WriteError<E>> {
        self.check_scope(current.scope())
            .map_err(WriteError::NotSent)?;
        let next = next_revision(current.article_revision)?;
        #[derive(Serialize)]
        struct Command<C> {
            expected_revision: u32,
            #[serde(flatten)]
            change: C,
        }
        let updated: ArticleManagement = self.write_json(
            Method::Post,
            format!("{}/{operation}", article_path(current.article_id)),
            &Command {
                expected_revision: current.article_revision,
                change,
            },
            200,
        )?;
        if updated.article_id != current.article_id || updated.article_revision != next {
            return Err(WriteError::Uncertain(ClientError::InvalidResponse));
        }
        Ok(self.scoped(updated))
    }
}
