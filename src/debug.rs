// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! `Debug` for what holds words of others. What is printed for a programmer ends up in logs, so it
//! shows numbers and ids only: no address, subject, name or text.

use crate::{FolderInfo, GroupCount, Hit, Memory, Query, Stored, Text};
use std::fmt::{Debug, Formatter, Result};

impl Debug for Query {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("Query")
            .field("text", &self.text.is_some())
            .field("from", &self.from.len())
            .field("to", &self.to.len())
            .field("with", &self.with.len())
            .field("folder", &self.folder.is_some())
            .field("after", &self.after)
            .field("before", &self.before)
            .field("unread", &self.unread)
            .field("notify", &self.notify)
            .field("unanswered", &self.unanswered)
            .field("attachment", &self.attachment)
            .field("lists", &self.lists)
            .field("everywhere", &self.everywhere)
            .finish_non_exhaustive()
    }
}

impl Debug for Hit {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("Hit")
            .field("handle", &self.handle)
            .field("id", &self.message.id)
            .field("size", &self.message.size)
            .finish_non_exhaustive()
    }
}

impl Debug for Text {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("Text")
            .field("text", &self.text.len())
            .field("hidden", &self.hidden.len())
            .field("partly", &self.partly)
            .field("cut", &self.cut)
            .field("garbled", &self.garbled)
            .field("link", &self.link)
            .finish()
    }
}

impl Debug for GroupCount {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("GroupCount")
            .field("total", &self.total)
            .field("unread", &self.unread)
            .field("answered", &self.answered)
            .field("list", &self.list)
            .finish_non_exhaustive()
    }
}

impl Debug for FolderInfo {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("FolderInfo")
            .field("id", &self.folder.id)
            .field("total", &self.total)
            .field("unread", &self.unread)
            .finish_non_exhaustive()
    }
}

impl Debug for Stored {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_struct("Stored")
            .field("handle", &self.handle)
            .field("id", &self.message.id)
            .finish_non_exhaustive()
    }
}

impl Debug for Memory {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let (folders, mail, mailboxes) = self.counts();
        f.debug_struct("Memory")
            .field("folders", &folders)
            .field("mail", &mail)
            .field("other_mailboxes", &mailboxes)
            .finish_non_exhaustive()
    }
}
