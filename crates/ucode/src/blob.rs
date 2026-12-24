//! Walking the blob: Intel updates, then AMD containers. In that order
//! only: inside a container a patch section starts with the dword 1, as an
//! Intel update does, so an Intel update after one cannot be told apart.

use crate::amd::{MAGIC, Patch, Table};
use crate::dword;
use crate::intel::Update;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item<'a> {
    Intel(Update<'a>),
    Amd(Patch<'a>),
}

/// The blob made no sense from this offset on; nothing past it is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub offset: usize,
}

/// Iterates over every update and patch; an [`Unreadable`] is the last item.
pub struct Walk<'a> {
    blob: &'a [u8],
    at: usize,
    table: Option<Table<'a>>,
}

pub fn walk(blob: &[u8]) -> Walk<'_> {
    Walk {
        blob,
        at: 0,
        table: None,
    }
}

impl<'a> Walk<'a> {
    fn item(&mut self) -> Option<Item<'a>> {
        let mut rest = &self.blob[self.at..];
        while dword(rest, 0) == Some(MAGIC) {
            let (table, len) = Table::parse(rest)?;
            self.table = Some(table);
            self.at += len;
            rest = &rest[len..];
        }
        let (item, len) = match self.table {
            None => {
                let u = Update::parse(rest)?;
                (Item::Intel(u), u.size())
            }
            Some(table) => {
                let (p, len) = Patch::parse(rest, table)?;
                (Item::Amd(p), len)
            }
        };
        self.at += len;
        Some(item)
    }
}

impl<'a> Iterator for Walk<'a> {
    type Item = Result<Item<'a>, Unreadable>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.blob.len() {
            return None;
        }
        let item = self.item();
        if item.is_none() {
            let offset = self.at;
            self.at = self.blob.len();
            // A container with no patches at the very end is not an error.
            return (offset < self.blob.len()).then_some(Err(Unreadable { offset }));
        }
        item.map(Ok)
    }
}
