//! Which open items are whose: the area of an item comes from the company's roles, the people
//! of an area from its members. With one active person in an area everything is simply theirs.
use crate::access::{
    MANAGE,
    model::{Member, RoleView},
};
use erp4us_record_file::task::{TakenOver, WorkItem};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The person's own items that never go to an area (assistant proposals).
pub(super) const PERSONAL: &str = "personal";

/// Users and roles of the company; `None` where Registry does not manage users (the identity
/// policy's principals): then every item the person may act on is theirs.
pub(super) struct Company {
    pub(super) roles: Vec<RoleView>,
    pub(super) members: Vec<Member>,
}

/// An item with what the caller can do with it.
#[derive(Serialize)]
pub(super) struct Shown {
    #[serde(flatten)]
    pub(super) item: WorkItem,
    /// More than one active person works this area: the item can be taken over.
    pub(super) shared: bool,
}

#[derive(Default, Serialize)]
pub(super) struct Sections {
    pub(super) mine: Vec<Shown>,
    pub(super) unowned: Vec<Shown>,
    pub(super) others: Vec<Shown>,
}

/// One derived item, with the permission that does its step.
pub(super) struct Open {
    pub(super) item: WorkItem,
    pub(super) act: &'static str,
}

/// The people of the area that does `act`, whose default role is `area`: members of that role
/// or of an own (not predefined) role with the permission. Administrators only stand in when
/// nobody else is there. Returns everyone and those present (not absent).
fn people(company: &Company, area: &str, act: &str, absent: &BTreeSet<Uuid>) -> People {
    let admin = |role: &RoleView| role.permissions.contains(MANAGE);
    let working: BTreeSet<&str> = company
        .roles
        .iter()
        .filter(|role| {
            !admin(role) && role.permissions.contains(act) && (role.id == area || !role.predefined)
        })
        .map(|role| role.id.as_str())
        .collect();
    let admins: BTreeSet<&str> = company
        .roles
        .iter()
        .filter(|role| admin(role))
        .map(|role| role.id.as_str())
        .collect();
    let with = |roles: &BTreeSet<&str>| -> BTreeSet<Uuid> {
        company
            .members
            .iter()
            .filter(|member| {
                member.enabled && member.roles.iter().any(|r| roles.contains(r.as_str()))
            })
            .map(|member| member.subject)
            .collect()
    };
    let all = with(&working);
    let present: BTreeSet<Uuid> = all.difference(absent).copied().collect();
    if present.is_empty() {
        let all = with(&admins);
        let present = all.difference(absent).copied().collect();
        return (all, present);
    }
    (all, present)
}

/// Whether `me` is one of the people of the area that does `act`.
pub(super) fn in_area(
    company: &Company,
    area: &str,
    act: &str,
    me: Uuid,
    absent: &BTreeSet<Uuid>,
) -> bool {
    people(company, area, act, absent).0.contains(&me)
}

/// Everyone of an area and those present.
type People = (BTreeSet<Uuid>, BTreeSet<Uuid>);

/// Sorts the caller's items into mine, open in the area and taken over by others.
/// `taken` maps item ids to who took them over; absent people's items are open again.
pub(super) fn arrange(
    me: Uuid,
    company: Option<&Company>,
    open: Vec<Open>,
    taken: &BTreeMap<String, TakenOver>,
    absent: &BTreeSet<Uuid>,
) -> Sections {
    let mut sections = Sections::default();
    let mut areas: BTreeMap<(String, &'static str), People> = BTreeMap::new();
    for Open { mut item, act } in open {
        let personal = item.area == PERSONAL;
        let (in_area, present) = match company {
            Some(company) if !personal => {
                let (all, present) = areas
                    .entry((item.area.clone(), act))
                    .or_insert_with(|| people(company, &item.area, act, absent));
                (all.contains(&me), present.clone())
            }
            _ => (true, BTreeSet::from([me])),
        };
        if !in_area {
            continue;
        }
        let shared = present.len() > 1;
        item.taken_over_by = None;
        if !shared {
            sections.mine.push(Shown { item, shared });
            continue;
        }
        let taker = taken
            .get(&item.id)
            .filter(|taker| {
                taker
                    .id
                    .parse::<Uuid>()
                    .is_ok_and(|id| present.contains(&id))
            })
            .cloned();
        let section = match &taker {
            Some(taker) if taker.id == me.to_string() => &mut sections.mine,
            Some(_) => &mut sections.others,
            None => &mut sections.unowned,
        };
        item.taken_over_by = taker;
        section.push(Shown { item, shared });
    }
    for section in [
        &mut sections.mine,
        &mut sections.unowned,
        &mut sections.others,
    ] {
        section.sort_by(|a, b| {
            let key = |shown: &Shown| {
                (
                    std::cmp::Reverse(shown.item.severity as u8),
                    shown.item.due.is_none(),
                    shown.item.due.clone(),
                    shown.item.since.clone(),
                    shown.item.id.clone(),
                )
            };
            key(a).cmp(&key(b))
        });
    }
    sections
}
