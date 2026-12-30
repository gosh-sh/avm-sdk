use std::cmp::Ordering;
use std::ops::Deref;
use std::sync::Arc;

use imbl::Vector;

type Key = [u8; 64];

#[derive(Clone, Debug)]
pub(super) struct Page<V>(Arc<Vec<(Key, V)>>, Option<std::ops::Range<usize>>);

impl<V> Page<V> {
    fn new(values: Vec<(Key, V)>) -> Self {
        Self(Arc::new(values), None)
    }

    fn slice(&self, range: std::ops::Range<usize>) -> Self {
        let start = self.1.as_ref().map_or(0, |range| range.start);
        Self(self.0.clone(), Some(start + range.start..start + range.end))
    }

    fn unique(&mut self) -> bool {
        self.1.is_none() && Arc::get_mut(&mut self.0).is_some()
    }

    fn join(&mut self, right: &Self) -> bool {
        let left = self.1.clone().unwrap_or(0..self.0.len());
        let other = right.1.clone().unwrap_or(0..right.0.len());
        if !Arc::ptr_eq(&self.0, &right.0) || left.end != other.start {
            return false;
        }
        self.1 = if left.start == 0 && other.end == self.0.len() {
            None
        } else {
            Some(left.start..other.end)
        };
        true
    }
}

impl<V: Clone> Page<V> {
    fn make_mut(&mut self) -> &mut Vec<(Key, V)> {
        #[cfg(test)]
        if self.1.is_some() || Arc::strong_count(&self.0) > 1 {
            PAGE_EDIT_WORK.with(|work| {
                let [copies, joins] = work.get();
                work.set([copies + self.len(), joins]);
            });
        }
        if self.1.is_some() {
            *self = Self::new(self.to_vec());
        }
        Arc::make_mut(&mut self.0)
    }
}

impl<V> Deref for Page<V> {
    type Target = [(Key, V)];

    fn deref(&self) -> &Self::Target {
        self.1.as_ref().map_or(self.0.as_slice(), |range| &self.0[range.clone()])
    }
}

impl<'a, V> IntoIterator for &'a Page<V> {
    type IntoIter = std::slice::Iter<'a, (Key, V)>;
    type Item = &'a (Key, V);

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<V: Clone> IntoIterator for Page<V> {
    type IntoIter = std::vec::IntoIter<(Key, V)>;
    type Item = (Key, V);

    fn into_iter(self) -> Self::IntoIter {
        let values = if self.1.is_some() { self.to_vec() } else { Arc::unwrap_or_clone(self.0) };
        values.into_iter()
    }
}

const PAGE_CAPACITY: usize = 64;
#[cfg(test)]
std::thread_local! {
    pub(super) static INDEXED_PAGE_BORROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static DIRECTORY_FOCUS_SETUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Directory searches, in-page searches, and actual key comparisons.
    static SEARCH_WORK: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
    static SPLIT_PAGE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static PAGE_EDIT_WORK: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0; 2]) };
}

#[inline]
fn compare_keys(left: &Key, right: &Key) -> Ordering {
    #[cfg(test)]
    SEARCH_WORK.with(|work| {
        let [directory, page, comparisons] = work.get();
        work.set([directory, page, comparisons + 1]);
    });
    left.cmp(right)
}

fn search_page<V: Clone>(page: &Page<V>, key: &Key) -> Result<usize, usize> {
    #[cfg(test)]
    SEARCH_WORK.with(|work| {
        let [directory, page, comparisons] = work.get();
        work.set([directory, page + 1, comparisons]);
    });
    page.binary_search_by(|(stored, _)| compare_keys(stored, key))
}

pub(super) type Range<'a, V> = std::iter::Skip<
    std::iter::Flatten<imbl::vector::Iter<'a, Page<V>, imbl::shared_ptr::DefaultSharedPtr>>,
>;

/// Final ordered pages: RRB joins move page handles, not untouched account values.
#[derive(Clone, Debug)]
pub(super) struct AccountRecords<V: Clone> {
    pages: Vector<Page<V>>,
}

type DirectoryFocus<'a, V> = imbl::vector::Focus<'a, Page<V>, imbl::shared_ptr::DefaultSharedPtr>;

/// One immutable owner per batch: reuse directory traversal and the borrowed current page.
/// Values borrow the original owner, never the shorter-lived Focus.
pub(super) struct BatchRead<'a, V: Clone> {
    owner: &'a AccountRecords<V>,
    focus: Option<DirectoryFocus<'a, V>>,
    page_hint: Option<usize>,
    page: Option<&'a Page<V>>,
}

impl<'a, V: Clone> BatchRead<'a, V> {
    pub(super) fn get(&mut self, key: &Key) -> Option<&'a V> {
        let owner = self.owner;
        let focus = self.focus.get_or_insert_with(|| owner.directory_focus());
        let position = page_index_with_focus(focus, key, self.page_hint);
        if self.page_hint != Some(position) {
            #[cfg(test)]
            INDEXED_PAGE_BORROWS.with(|count| count.set(count.get() + 1));
            self.page = owner.pages.get(position);
            self.page_hint = Some(position);
        }
        let page = self.page?;
        page.binary_search_by(|(stored, _)| stored.cmp(key)).ok().map(|index| &page[index].1)
    }
}

// Same lower bound as scalar reads, including stale/backward hints and cropped pages.
fn page_index_with_focus<V>(
    pages: &mut DirectoryFocus<'_, V>,
    key: &Key,
    hint: Option<usize>,
) -> usize {
    let start = hint.filter(|start| {
        *start == 0
            || pages.get(*start - 1).is_some_and(|page| {
                compare_keys(&page.last().expect("nonempty page").0, key) == Ordering::Less
            })
    });
    #[cfg(test)]
    SEARCH_WORK.with(|work| {
        let [directory, page, comparisons] = work.get();
        work.set([directory + 1, page, comparisons]);
    });
    let (mut lower, mut upper) = if let Some(start) = start {
        // Ordered reads/edits seek across the gap, not the entire remaining directory.
        let mut lower = start;
        let mut upper = start;
        let mut step = 1usize;
        while upper < pages.len() {
            upper = upper.saturating_add(step).min(pages.len());
            if compare_keys(&pages.index(upper - 1).last().unwrap().0, key) != Ordering::Less {
                break;
            }
            lower = upper;
            step = step.saturating_mul(2);
        }
        (lower, upper)
    } else {
        (0, pages.len())
    };
    while lower < upper {
        let middle = lower + (upper - lower) / 2;
        if compare_keys(&pages.index(middle).last().expect("nonempty page").0, key).is_lt() {
            lower = middle + 1;
        } else {
            upper = middle;
        }
    }
    lower
}

pub(super) struct ReceivedEditCursor<V> {
    hint: usize,
    tail: Option<(usize, Page<V>, usize, usize)>,
    page: Vec<(Key, V)>,
    prefix: Vector<Page<V>>,
}

impl<V> Default for ReceivedEditCursor<V> {
    fn default() -> Self {
        Self { hint: 0, tail: None, page: Vec::new(), prefix: Vector::new() }
    }
}

impl<V: Clone + PartialEq> PartialEq for AccountRecords<V> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl<V: Clone + Eq> Eq for AccountRecords<V> {}

impl<V: Clone> AccountRecords<V> {
    pub(super) fn new() -> Self {
        Self { pages: Vector::new() }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.iter().count()
    }

    // Only a lookup-strategy bound, never the authoritative account count.
    pub(super) fn len_upper_bound(&self) -> usize {
        match self.pages.len() {
            0 => 0,
            1 => self.pages[0].len(),
            pages => (pages - 2)
                .saturating_mul(PAGE_CAPACITY)
                .saturating_add(self.pages.front().unwrap().len())
                .saturating_add(self.pages.back().unwrap().len()),
        }
    }

    fn directory_focus(&self) -> DirectoryFocus<'_, V> {
        #[cfg(test)]
        DIRECTORY_FOCUS_SETUPS.with(|count| count.set(count.get() + 1));
        self.pages.focus()
    }

    fn page_index(&self, key: &Key) -> usize {
        page_index_with_focus(&mut self.directory_focus(), key, None)
    }

    fn page_index_from(&self, key: &Key, start: usize) -> usize {
        page_index_with_focus(&mut self.directory_focus(), key, Some(start))
    }

    pub(super) fn batch_read(&self) -> BatchRead<'_, V> {
        BatchRead { owner: self, focus: None, page_hint: None, page: None }
    }

    pub(super) fn get(&self, key: &Key) -> Option<&V> {
        let page = self.pages.get(self.page_index(key))?;
        page.binary_search_by(|(stored, _)| stored.cmp(key)).ok().map(|index| &page[index].1)
    }

    #[cfg(test)]
    pub(super) fn get_from(&self, key: &Key, page_hint: &mut Option<usize>) -> Option<&V> {
        let position = page_hint
            .map_or_else(|| self.page_index(key), |position| self.page_index_from(key, position));
        *page_hint = Some(position);
        #[cfg(test)]
        INDEXED_PAGE_BORROWS.with(|count| count.set(count.get() + 1));
        let page = self.pages.get(position)?;
        page.binary_search_by(|(stored, _)| stored.cmp(key)).ok().map(|index| &page[index].1)
    }

    pub(super) fn insert(&mut self, key: Key, value: V) -> Option<V> {
        // A sorted restore appends to the last page without searching the directory.
        if self.pages.back().is_none_or(|page| page.last().unwrap().0 < key) {
            return self.insert_at(self.pages.len(), Err(0), key, value).0;
        }
        let position = self.page_index(&key);
        let index = self.pages.get(position).map_or(Err(0), |page| search_page(page, &key));
        self.insert_at(position, index, key, value).0
    }

    fn insert_at(
        &mut self,
        mut position: usize,
        index: Result<usize, usize>,
        key: Key,
        value: V,
    ) -> (Option<V>, usize) {
        let mut index = match index {
            Ok(index) => {
                let page = self.pages[position].make_mut();
                let previous = std::mem::replace(&mut page[index], (key, value)).1;
                return (Some(previous), position * PAGE_CAPACITY + index + 1);
            }
            Err(index) => index,
        };
        if position == self.pages.len() {
            if self.pages.back().is_some_and(|page| page.len() < PAGE_CAPACITY) {
                position -= 1;
                let page = self.pages.back_mut().unwrap().make_mut();
                index = page.len();
                if page.len() == page.capacity() {
                    page.reserve_exact(PAGE_CAPACITY - page.len());
                }
                page.push((key, value));
            } else {
                let mut page = Vec::with_capacity(PAGE_CAPACITY);
                page.push((key, value));
                self.pages.push_back(Page::new(page));
            }
        } else {
            let page = self.pages[position].make_mut();
            if page.len() == PAGE_CAPACITY {
                // Preserve the 32/33 split without growing a full Vec to 128 slots.
                let right_position = position + 1;
                let right = if index < PAGE_CAPACITY / 2 {
                    let right = page.split_off(PAGE_CAPACITY / 2 - 1);
                    page.insert(index, (key, value));
                    right
                } else {
                    let mut right = page.split_off(PAGE_CAPACITY / 2);
                    index -= PAGE_CAPACITY / 2;
                    right.reserve_exact(PAGE_CAPACITY - right.len());
                    right.insert(index, (key, value));
                    position = right_position;
                    right
                };
                self.pages.insert(right_position, Page::new(right));
            } else {
                if page.len() == page.capacity() {
                    page.reserve_exact(PAGE_CAPACITY - page.len());
                }
                page.insert(index, (key, value));
            }
        }
        (None, position * PAGE_CAPACITY + index + 1)
    }

    fn edit_position(&self, cursor: usize, key: &Key) -> (usize, Result<usize, usize>) {
        let mut position = cursor / PAGE_CAPACITY;
        let mut offset = cursor % PAGE_CAPACITY;
        let next = self.pages.get(position).and_then(|page| {
            if offset < page.len() {
                page.get(offset)
            } else {
                position += 1;
                offset = 0;
                self.pages.get(position).and_then(|page| page.first())
            }
        });
        let index = if next.is_some_and(|(stored, _)| compare_keys(stored, key) == Ordering::Equal)
        {
            Ok(offset)
        } else {
            position = self.page_index_from(key, position);
            self.pages.get(position).map_or(Err(0), |page| search_page(page, key))
        };
        (position, index)
    }

    fn edit_at(
        &mut self,
        cursor: &mut usize,
        position: usize,
        index: Result<usize, usize>,
        key: Key,
        value: Option<V>,
    ) -> Option<V> {
        if let Some(value) = value {
            let (previous, next) = self.insert_at(position, index, key, value);
            *cursor = next;
            return previous;
        }
        *cursor = position * PAGE_CAPACITY + index.unwrap_or_else(|index| index);
        let index = index.ok()?;
        let page = self.pages[position].make_mut();
        let previous = page.remove(index).1;
        if page.is_empty() {
            self.pages.remove(position);
        }
        Some(previous)
    }

    /// A scalar hint preserves bounded fallback for sparse or unordered inputs.
    #[cfg(test)]
    pub(super) fn edit_sorted(
        &mut self,
        cursor: &mut usize,
        key: Key,
        value: Option<V>,
    ) -> Option<V> {
        let (position, index) = self.edit_position(*cursor, &key);
        self.edit_at(cursor, position, index, key, value)
    }

    #[cfg(test)]
    pub(super) fn edit_received(
        &mut self,
        cursor: &mut ReceivedEditCursor<V>,
        key: Key,
        value: Option<V>,
    ) {
        self.update_received(cursor, key, |_| Some(value));
    }

    /// Read and replace at the same position. None preserves the previous value;
    /// Some(None) removes it. Only the exclusive final page is filled.
    pub(super) fn update_received(
        &mut self,
        cursor: &mut ReceivedEditCursor<V>,
        key: Key,
        update: impl FnOnce(Option<&V>) -> Option<Option<V>>,
    ) {
        self.update_received_with_capacity(cursor, key, |_, remaining| remaining, update);
    }

    pub(super) fn update_received_with_capacity(
        &mut self,
        cursor: &mut ReceivedEditCursor<V>,
        key: Key,
        page_capacity: impl FnOnce(&Key, usize) -> usize,
        update: impl FnOnce(Option<&V>) -> Option<Option<V>>,
    ) {
        if let Some((_, original, _, next)) = &mut cursor.tail {
            let suffix = &original[*next..];
            let found = if suffix.first().is_some_and(|(stored, _)| *stored == key) {
                Some(*next)
            } else {
                suffix.binary_search_by(|(stored, _)| stored.cmp(&key)).ok().map(|i| *next + i)
            };
            if let Some(found) = found.filter(|found| *found == *next) {
                let Some(value) = update(Some(&original[found].1)) else { return };
                if let Some(value) = value {
                    cursor.page.push((key, value));
                }
                *next = found + 1;
                if *next == original.len() || cursor.page.len() == PAGE_CAPACITY {
                    self.flush_received_page(cursor);
                }
                return;
            }
            self.flush_received_page(cursor);
        }
        if cursor.prefix.back().is_some_and(|page| page.last().unwrap().0 >= key) {
            self.finish_received(cursor);
        }
        let (position, index) = self.edit_position(cursor.hint, &key);
        let previous = index.ok().map(|index| &self.pages[position][index].1);
        let Some(value) = update(previous) else {
            cursor.hint =
                position * PAGE_CAPACITY + index.map_or_else(|index| index, |index| index + 1);
            return;
        };
        if self.pages.get(position).is_some() && (!self.pages[position].unique() || index.is_err())
        {
            let original = self.pages[position].clone();
            let start = index.unwrap_or_else(|index| index);
            let next = start + usize::from(index.is_ok());
            let remaining =
                (original.len() - start + usize::from(index.is_err())).min(PAGE_CAPACITY);
            cursor.page = Vec::with_capacity(if remaining == 1 {
                remaining
            } else {
                page_capacity(&original.last().expect("nonempty page").0, remaining).min(remaining)
            });
            if let Some(value) = value {
                cursor.page.push((key, value));
            }
            let complete = next == original.len();
            cursor.tail = Some((position, original, start, next));
            if complete {
                self.flush_received_page(cursor);
            }
            return;
        }
        match value {
            Some(value)
                if position == self.pages.len()
                    && self.pages.back_mut().is_none_or(|page| !page.unique()) =>
            {
                self.pages.push_back(Page::new(vec![(key, value)]));
                cursor.hint = position * PAGE_CAPACITY + 1;
            }
            value => {
                self.edit_at(&mut cursor.hint, position, index, key, value);
            }
        }
    }

    pub(super) fn finish_received(&mut self, cursor: &mut ReceivedEditCursor<V>) {
        self.flush_received_page(cursor);
        if !cursor.prefix.is_empty() {
            cursor.prefix.append(std::mem::take(&mut self.pages));
            self.pages = std::mem::take(&mut cursor.prefix);
            cursor.hint = 0;
            #[cfg(test)]
            PAGE_EDIT_WORK.with(|work| {
                let [copies, joins] = work.get();
                work.set([copies, joins + 1]);
            });
        }
    }

    fn flush_received_page(&mut self, cursor: &mut ReceivedEditCursor<V>) {
        let Some((mut position, original, start, next)) = cursor.tail.take() else { return };
        let page = std::mem::take(&mut cursor.page);
        if start == 0 && next == original.len() {
            if page.is_empty() {
                self.pages.remove(position);
            } else {
                self.pages[position] = Page::new(page);
                position += 1;
            }
            cursor.hint = position * PAGE_CAPACITY;
            return;
        }
        // Keep the untouched suffix separate until the ordered batch finishes.
        let mut suffix = self.pages.split_off(position);
        suffix.pop_front().expect("replaced metadata page exists");
        let preceding = std::mem::replace(&mut self.pages, suffix);
        // Avoid an RRB tree merge for a bounded fragment of page handles.
        if preceding.len() <= PAGE_CAPACITY {
            cursor.prefix.extend(preceding);
        } else {
            cursor.prefix.append(preceding);
        }
        if start != 0 {
            cursor.prefix.push_back(original.slice(0..start));
        }
        if !page.is_empty() {
            cursor.prefix.push_back(Page::new(page));
        }
        if next < original.len() {
            self.pages.push_front(original.slice(next..original.len()));
        }
        cursor.hint = 0;
    }

    #[cfg(test)]
    pub(super) fn remove(&mut self, key: &Key) -> Option<V> {
        let position = self.page_index(key);
        let page = self.pages.get(position)?;
        let index = page.binary_search_by(|(stored, _)| stored.cmp(key)).ok()?;
        let page = self.pages[position].make_mut();
        let value = page.remove(index).1;
        if page.is_empty() {
            self.pages.remove(position);
        }
        Some(value)
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = (&Key, &V)> {
        self.pages.iter().flatten().map(|(key, value)| (key, value))
    }

    pub(super) fn keys(&self) -> impl DoubleEndedIterator<Item = &Key> {
        self.pages.iter().flatten().map(|(key, _)| key)
    }

    #[cfg(test)]
    pub(super) fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.pages.iter().flatten().map(|(_, value)| value)
    }

    pub(super) fn range_from(&self, key: Key) -> Range<'_, V> {
        let page = self.page_index(&key);
        let offset = self.pages.get(page).map_or(0, |values| {
            values.binary_search_by(|(stored, _)| stored.cmp(&key)).unwrap_or_else(|index| index)
        });
        self.pages.focus().narrow(page..).into_iter().flatten().skip(offset)
    }

    pub(super) fn split_off(&mut self, key: &Key) -> Self {
        if self.pages.front().is_some_and(|page| key <= &page[0].0) {
            return std::mem::take(self);
        }
        Self { pages: self.split_pages(key) }
    }

    fn split_pages(&mut self, key: &Key) -> Vector<Page<V>> {
        let position = self.page_index(key);
        if position == self.pages.len() {
            return Vector::new();
        }
        let mut pages = self.pages.split_off(position);
        let boundary = pages.pop_front().expect("boundary page exists");
        let offset =
            boundary.binary_search_by(|(stored, _)| stored.cmp(key)).unwrap_or_else(|index| index);
        if offset == 0 {
            pages.push_front(boundary);
        } else {
            self.pages.push_back(boundary.slice(0..offset));
            if offset < boundary.len() {
                pages.push_front(boundary.slice(offset..boundary.len()));
            }
        }
        pages
    }

    pub(super) fn retain_ranges(&self, ranges: &[(Key, Option<Key>)]) -> Self {
        let mut remaining = self.clone();
        let mut retained = Self::new();
        for (lower, upper) in ranges {
            let mut selected = remaining.split_off(lower);
            remaining = upper.as_ref().map_or_else(Self::new, |upper| selected.split_off(upper));
            retained.append(selected);
        }
        retained
    }

    // The snapshot owner has already checked range order and destination emptiness.
    pub(super) fn import_ranges(&self, source: &Self, ranges: &[(Key, Option<Key>)]) -> Self {
        let mut remaining = self.clone();
        let mut source_remaining = source.clone();
        let mut joined = Self::new();
        for (lower, upper) in ranges {
            let mut selected = remaining.split_off(lower);
            joined.append(remaining);
            remaining = upper.as_ref().map_or_else(Self::new, |upper| selected.split_off(upper));
            let mut selected = source_remaining.split_off(lower);
            source_remaining =
                upper.as_ref().map_or_else(Self::new, |upper| selected.split_off(upper));
            joined.append(selected);
        }
        joined.append(remaining);
        joined
    }

    pub(super) fn append(&mut self, mut other: Self) {
        if other.pages.is_empty() {
            return;
        }
        if self.pages.is_empty() {
            self.pages = other.pages;
            return;
        }
        if self.pages.back_mut().unwrap().join(other.pages.front().unwrap()) {
            other.pages.pop_front();
        }
        self.pages.append(other.pages);
    }
}

impl<V: Clone> Default for AccountRecords<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Clone> Extend<(Key, V)> for AccountRecords<V> {
    fn extend<I: IntoIterator<Item = (Key, V)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}

impl<V: Clone> FromIterator<(Key, V)> for AccountRecords<V> {
    fn from_iter<I: IntoIterator<Item = (Key, V)>>(iter: I) -> Self {
        let mut records = Self::new();
        records.extend(iter);
        records
    }
}

impl<V: Clone> IntoIterator for AccountRecords<V> {
    type IntoIter = std::iter::Flatten<
        imbl::vector::ConsumingIter<Page<V>, imbl::shared_ptr::DefaultSharedPtr>,
    >;
    type Item = (Key, V);

    fn into_iter(self) -> Self::IntoIter {
        self.pages.into_iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use super::*;

    struct Value(usize, Arc<AtomicUsize>);

    impl Clone for Value {
        fn clone(&self) -> Self {
            self.1.fetch_add(1, Ordering::Relaxed);
            Self(self.0, self.1.clone())
        }
    }

    fn key(index: u32) -> Key {
        let mut key = [0; 64];
        key[..4].copy_from_slice(&index.to_be_bytes());
        key
    }

    #[test]
    fn scalar_directory_lookup_preserves_cropped_sparse_and_borrowed_values() {
        const COUNT: u32 = 16_385;
        let clones = Arc::new(AtomicUsize::new(0));
        let parent = (0..COUNT)
            .map(|i| (key(i * 2 + 2), Value(i as usize, clones.clone())))
            .collect::<AccountRecords<_>>();
        let expected = (0..COUNT).map(|i| (key(i * 2 + 2), i as usize)).collect::<BTreeMap<_, _>>();
        let singleton =
            [(key(128), Value(63, clones.clone()))].into_iter().collect::<AccountRecords<_>>();
        let singleton_expected = BTreeMap::from([(key(128), 63)]);
        let mut cropped = parent.clone().split_off(&key(131));
        drop(cropped.split_off(&key(32_517)));
        let cropped_expected =
            expected.range(key(131)..key(32_517)).map(|(k, v)| (*k, *v)).collect();
        let mut sparse = parent.clone();
        let mut sparse_expected = expected.clone();
        for i in (0..COUNT).step_by(97) {
            sparse.remove(&key(i * 2 + 2));
            sparse_expected.remove(&key(i * 2 + 2));
        }
        let mut queries = (0..COUNT * 2 + 4).step_by(257).map(key).collect::<Vec<_>>();
        queries.extend(
            [
                0,
                1,
                2,
                63,
                64,
                65,
                127,
                128,
                129,
                130,
                131,
                132,
                32_516,
                32_517,
                COUNT * 2,
                COUNT * 2 + 1,
                COUNT * 2 + 2,
                u32::MAX,
                128,
                2,
            ]
            .map(key),
        );
        queries.reverse();
        clones.store(0, Ordering::Relaxed);
        for (records, expected) in [
            (&AccountRecords::new(), &BTreeMap::new()),
            (&singleton, &singleton_expected),
            (&parent, &expected),
            (&cropped, &cropped_expected),
            (&sparse, &sparse_expected),
        ] {
            for key in &queries {
                let linear_page = records
                    .pages
                    .iter()
                    .position(|page| page.last().unwrap().0 >= *key)
                    .unwrap_or(records.pages.len());
                assert_eq!(records.page_index(key), linear_page);
                let actual = records.get(key);
                assert_eq!(actual.map(|value| value.0), expected.get(key).copied());
                let linear_value =
                    records.iter().find(|(stored, _)| *stored == key).map(|(_, v)| v);
                match (actual, linear_value) {
                    (Some(actual), Some(linear)) => assert!(std::ptr::eq(actual, linear)),
                    (None, None) => {}
                    _ => panic!("point lookup disagrees with retained iteration"),
                }
            }
        }
        assert_eq!(clones.load(Ordering::Relaxed), 0, "reads must not clone retained values");
        assert!(parent.iter().map(|(key, value)| (*key, value.0)).eq(expected));
    }

    #[test]
    fn edit_partitions_rejoin_exact_counts_without_counting_untouched_pages() {
        let clones = Arc::new(AtomicUsize::new(0));
        let parent = (0..4096_u32)
            .map(|i| (key(i * 2), Value(i as usize, clones.clone())))
            .collect::<AccountRecords<_>>();
        let mut expected =
            (0..4096_u32).map(|i| (key(i * 2), i as usize)).collect::<BTreeMap<_, _>>();
        let mut prefix = parent.clone();
        let mut parts = Vec::new();
        SPLIT_PAGE_VISITS.set(0);
        for cut in [8192, 4096, 1024, 0] {
            parts.push(prefix.split_off(&key(cut)));
        }
        parts.push(prefix);
        parts.reverse();
        for (partition, part) in parts.iter_mut().enumerate() {
            let keys = part.keys().copied().collect::<Vec<_>>();
            let mut cursor = ReceivedEditCursor::default();
            for (index, key) in keys.into_iter().enumerate() {
                let value = (partition != 1 && index % 3 != 0).then_some(index + 17);
                part.update_received(&mut cursor, key, |previous| {
                    assert!(previous.is_some());
                    Some(value.map(|value| Value(value, clones.clone())))
                });
                match value {
                    Some(value) => {
                        expected.insert(key, value);
                    }
                    None => {
                        expected.remove(&key);
                    }
                }
            }
            part.finish_received(&mut cursor);
        }
        assert!(parts[1].pages.is_empty());
        for (partition, inserted) in [(2, 1025), (4, 8193)] {
            let mut cursor = ReceivedEditCursor::default();
            parts[partition].update_received(&mut cursor, key(inserted), |previous| {
                assert!(previous.is_none());
                Some(Some(Value(91, clones.clone())))
            });
            parts[partition].finish_received(&mut cursor);
            expected.insert(key(inserted), 91);
        }
        let mut joined = AccountRecords::new();
        for part in parts {
            joined.append(part);
        }
        assert_eq!(SPLIT_PAGE_VISITS.get(), 0);
        assert_eq!(joined.len(), expected.len());
        assert!(joined.iter().map(|(key, value)| (*key, value.0)).eq(expected));
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        assert_eq!(parent.len(), 4096);
        assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
    }

    #[test]
    fn outer_splits_reuse_known_cardinality_without_visiting_pages() {
        for count in [0, 1, 65, 10_000_u32] {
            let clones = Arc::new(AtomicUsize::new(0));
            let parent = (0..count)
                .map(|i| (key(i * 2 + 2), Value(i as usize, clones.clone())))
                .collect::<AccountRecords<_>>();
            for cut in [key(0), key(2), key(count * 2 + 3)] {
                let mut left = parent.clone();
                SPLIT_PAGE_VISITS.set(0);
                let right = left.split_off(&cut);
                let visits = SPLIT_PAGE_VISITS.get();
                assert_eq!(visits, 0, "count={count}, cut={cut:?}");
                assert_eq!(left.len() + right.len(), count as usize);
                assert!(left.keys().all(|key| key < &cut));
                assert!(right.keys().all(|key| key >= &cut));
                left.append(right);
                assert!(left
                    .iter()
                    .zip(parent.iter())
                    .all(|(a, b)| a.0 == b.0 && a.1 .0 == b.1 .0));
            }
            SPLIT_PAGE_VISITS.set(0);
            let retained = parent.retain_ranges(&[(key(0), None)]);
            assert_eq!(SPLIT_PAGE_VISITS.get(), 0);
            assert_eq!(retained.len(), count as usize);
            assert_eq!(clones.load(Ordering::Relaxed), 0);
            assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
        }
    }

    #[test]
    fn lookup_bound_covers_fragmented_and_cropped_pages_without_counting_them() {
        for count in [0, 1, 65, 1024_u32] {
            let mut parent = (0..count).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
            for i in (0..count).step_by(3) {
                parent.remove(&key(i * 2));
            }
            assert!(parent.len_upper_bound() >= parent.len());
            for cut in [1, 33, 121, 513, 1025] {
                let mut left = parent.clone();
                SPLIT_PAGE_VISITS.set(0);
                let right = left.split_off(&key(cut));
                assert_eq!(SPLIT_PAGE_VISITS.get(), 0);
                assert!(left.len_upper_bound() >= left.len());
                assert!(right.len_upper_bound() >= right.len());
                assert_eq!(left.len() + right.len(), parent.len());
                left.append(right);
                assert_eq!(left, parent);
            }
        }
    }

    #[test]
    fn received_sparse_ranges_and_partition_joins_clone_no_unchanged_values() {
        let clones = Arc::new(AtomicUsize::new(0));
        let parent = (0..10_000_u32)
            .map(|i| (key(i * 2), Value(i as usize, clones.clone())))
            .collect::<AccountRecords<_>>();
        let mut left = parent.clone();
        let mut right = left.split_off(&key(10_003));
        let mut expected =
            parent.iter().map(|(key, value)| (*key, value.0)).collect::<BTreeMap<_, _>>();
        for records in [&mut left, &mut right] {
            let lower = *records.keys().next().unwrap();
            let upper = *records.keys().next_back().unwrap();
            let mut cursor = ReceivedEditCursor::default();
            for i in (0..20_000).step_by(97) {
                let key = key(i);
                if key < lower || key > upper {
                    continue;
                }
                let next = (i % 3 != 0).then_some(i as usize + 30_000);
                records.edit_received(
                    &mut cursor,
                    key,
                    next.map(|value| Value(value, clones.clone())),
                );
                if let Some(value) = next {
                    expected.insert(key, value);
                } else {
                    expected.remove(&key);
                }
            }
            records.finish_received(&mut cursor);
        }
        left.append(right);
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        assert!(left.iter().map(|(key, value)| (*key, value.0)).eq(expected.into_iter()));
        assert!(parent
            .iter()
            .enumerate()
            .all(|(i, (k, value))| *k == key(i as u32 * 2) && value.0 == i));
        assert!(left.pages.iter().all(|page| !page.is_empty() && page.len() <= PAGE_CAPACITY));
    }

    fn assert_records(records: &AccountRecords<u32>, expected: &BTreeMap<Key, u32>) {
        assert_eq!(records.len(), expected.len());
        assert!(records.iter().eq(expected.iter()));
        assert!(records.pages.iter().all(|page| !page.is_empty() && page.len() <= PAGE_CAPACITY));
    }

    #[test]
    fn received_dense_replacement_clones_no_old_values() {
        for count in [1, 63, 64, 65, 129, 10_000_u32] {
            let clones = Arc::new(AtomicUsize::new(0));
            let parent = (0..count)
                .map(|i| (key(i), Value(i as usize, clones.clone())))
                .collect::<AccountRecords<_>>();
            let mut next = parent.clone();
            let mut cursor = ReceivedEditCursor::default();
            for i in 0..count {
                next.edit_received(
                    &mut cursor,
                    key(i),
                    Some(Value((i + count) as usize, clones.clone())),
                );
            }
            next.finish_received(&mut cursor);
            assert_eq!(clones.load(Ordering::Relaxed), 0, "count={count}");
            assert_eq!(next.len(), count as usize);
            assert!(parent.iter().enumerate().all(|(i, (k, v))| *k == key(i as u32) && v.0 == i));
            assert!(next
                .iter()
                .enumerate()
                .all(|(i, (k, v))| { *k == key(i as u32) && v.0 == i + count as usize }));
            assert!(next.pages.iter().all(|page| !page.is_empty()
                && page.len() <= PAGE_CAPACITY
                && page.0.capacity() <= PAGE_CAPACITY));
        }
    }

    #[test]
    fn sparse_received_edits_join_the_remaining_directory_once() {
        let clones = Arc::new(AtomicUsize::new(0));
        let parent = (0..65_536)
            .map(|i| (key(i), Value(i as usize, clones.clone())))
            .collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut cursor = ReceivedEditCursor::default();
        PAGE_EDIT_WORK.with(|work| work.set([0; 2]));
        for i in (1..65_536).step_by(257) {
            next.update_received(&mut cursor, key(i), |old| {
                assert_eq!(old.unwrap().0, i as usize);
                Some(Some(Value(i as usize + 65_536, clones.clone())))
            });
        }
        next.finish_received(&mut cursor);
        assert_eq!(PAGE_EDIT_WORK.with(std::cell::Cell::get), [0, 1]);
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        assert_eq!(next.len(), 65_536);
        assert!(parent.iter().enumerate().all(|(i, (k, v))| *k == key(i as u32) && v.0 == i));
        assert!(next.iter().enumerate().all(|(i, (k, v))| {
            *k == key(i as u32) && v.0 == i + if i > 0 && (i - 1) % 257 == 0 { 65_536 } else { 0 }
        }));
    }

    #[test]
    fn received_page_capacity_tracks_the_known_edit_range() {
        for step in [1, 3, 65, 257] {
            let clones = Arc::new(AtomicUsize::new(0));
            let parent = (0..4_096)
                .map(|i| (key(i), Value(i as usize, clones.clone())))
                .collect::<AccountRecords<_>>();
            let edits = (1..4_096).step_by(step).map(key).collect::<Vec<_>>();
            let mut next = parent.clone();
            let mut cursor = ReceivedEditCursor::default();
            for (position, key) in edits.iter().copied().enumerate() {
                next.update_received_with_capacity(
                    &mut cursor,
                    key,
                    |last, remaining| {
                        assert!(remaining > 1, "a one-slot page needs no capacity search");
                        edits[position..].partition_point(|key| key <= last).min(remaining)
                    },
                    |previous| Some(Some(Value(previous.unwrap().0 + 4_096, clones.clone()))),
                );
            }
            next.finish_received(&mut cursor);
            assert_eq!(clones.load(Ordering::Relaxed), 0);
            assert_eq!(next.len(), parent.len());
            for ((key, old), (next_key, new)) in parent.iter().zip(next.iter()) {
                assert_eq!(key, next_key);
                assert_eq!(new.0, old.0 + if edits.binary_search(key).is_ok() { 4_096 } else { 0 });
            }
            for page in &next.pages {
                if page.iter().all(|(_, value)| value.0 >= 4_096) {
                    let old_page = &parent.pages[parent.page_index(&page[0].0)];
                    let selected = edits
                        .iter()
                        .filter(|key| **key >= old_page[0].0 && **key <= old_page.last().unwrap().0)
                        .count();
                    assert!(page.0.capacity() <= selected.min(PAGE_CAPACITY));
                }
            }
            assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
        }
    }

    #[test]
    fn received_updates_read_the_replacement_slot_without_cloning_old_values() {
        let clones = Arc::new(AtomicUsize::new(0));
        let parent = (0..10_000)
            .map(|i| (key(i), Value(i as usize, clones.clone())))
            .collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut cursor = ReceivedEditCursor::default();
        let mut reads = 0;
        SEARCH_WORK.with(|work| work.set([0; 3]));
        for i in 0..10_000 {
            let final_page = cursor.tail.as_ref().map(|tail| (tail.0, cursor.page.as_ptr()));
            next.update_received(&mut cursor, key(i), |previous| {
                reads += 1;
                assert_eq!(previous.unwrap().0, i as usize);
                Some(Some(Value(i as usize + 10_000, clones.clone())))
            });
            if let Some((position, allocation)) = final_page {
                let current = if cursor.tail.is_some() {
                    cursor.page.as_ptr()
                } else {
                    next.pages[position].as_ptr()
                };
                assert_eq!(current, allocation, "the final page is moved, not copied");
            }
            if let Some((position, _, _, _)) = &cursor.tail {
                assert!(Arc::ptr_eq(&next.pages[*position].0, &parent.pages[*position].0));
            }
        }
        next.finish_received(&mut cursor);
        let [directory, page, _] = SEARCH_WORK.with(std::cell::Cell::get);
        assert!(directory <= 1 && page <= 1);
        assert_eq!(reads, 10_000);
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
        assert!(next.iter().enumerate().all(|(i, (_, value))| value.0 == i + 10_000));
    }

    #[test]
    fn received_conditional_updates_preserve_noops_and_sparse_prior_values() {
        let parent = (0..129).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut cursor = ReceivedEditCursor::default();
        for i in 0..129 {
            next.update_received(&mut cursor, key(i * 2), |previous| {
                assert_eq!(previous, Some(&i));
                None
            });
        }
        assert!(next
            .pages
            .iter()
            .zip(parent.pages.iter())
            .all(|(left, right)| { Arc::ptr_eq(&left.0, &right.0) }));
        let mut expected =
            parent.iter().map(|(key, value)| (*key, *value)).collect::<BTreeMap<_, _>>();
        for (i, change) in [
            (0, Some(Some(700))),
            (4, None),
            (6, Some(None)),
            (3, Some(Some(777))),
            (4, Some(Some(111))),
            (2000, None),
            (500, Some(Some(3))),
            (0, None),
            (250, Some(None)),
        ] {
            next.update_received(&mut cursor, key(i), |previous| {
                assert_eq!(previous, expected.get(&key(i)));
                change
            });
            match change {
                Some(Some(value)) => {
                    expected.insert(key(i), value);
                }
                Some(None) => {
                    expected.remove(&key(i));
                }
                None => {}
            }
        }
        next.finish_received(&mut cursor);
        assert_records(&next, &expected);
        assert!(parent.iter().enumerate().all(|(i, (_, value))| *value == i as u32));
    }

    #[test]
    fn received_partition_replacement_keeps_no_boundary_copies() {
        for (count, cuts) in [
            (129_u32, vec![32, 64, 96]),
            (129, vec![1, 63, 65, 128]),
            (10_000, vec![2_500, 5_000, 7_500]),
        ] {
            let clones = Arc::new(AtomicUsize::new(0));
            let parent = (0..count)
                .map(|i| (key(i), Value(i as usize, clones.clone())))
                .collect::<AccountRecords<_>>();
            let mut left = parent.clone();
            let mut parts = Vec::new();
            for cut in cuts.iter().rev() {
                parts.push(left.split_off(&key(*cut)));
            }
            parts.push(left);
            parts.reverse();
            assert_eq!(clones.load(Ordering::Relaxed), 0);
            let mut next = AccountRecords::new();
            for mut part in parts {
                let keys = part.keys().copied().collect::<Vec<_>>();
                let mut cursor = ReceivedEditCursor::default();
                for k in keys {
                    let i = u32::from_be_bytes(k[..4].try_into().unwrap());
                    part.edit_received(
                        &mut cursor,
                        k,
                        Some(Value((i + count) as usize, clones.clone())),
                    );
                }
                part.finish_received(&mut cursor);
                next.append(part);
            }
            assert_eq!(clones.load(Ordering::Relaxed), 0);
            assert_eq!(next.len(), count as usize);
            assert!(parent.iter().enumerate().all(|(i, (_, v))| v.0 == i));
            assert!(next
                .iter()
                .enumerate()
                .all(|(i, (k, v))| { *k == key(i as u32) && v.0 == i + count as usize }));
        }
    }

    #[test]
    fn received_edits_preserve_sparse_unordered_and_empty_page_behavior() {
        let parent = (0..129).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut expected = parent.iter().map(|(k, v)| (*k, *v)).collect::<BTreeMap<_, _>>();
        let mut cursor = ReceivedEditCursor::default();
        for (i, value) in [
            (0, Some(999)),
            (4, None),
            (6, Some(1001)),
            (3, Some(777)),
            (4, Some(111)),
            (2000, None),
            (500, Some(3)),
            (0, Some(42)),
            (250, None),
            (2, None),
            (256, Some(99)),
        ] {
            next.edit_received(&mut cursor, key(i), value);
            match value {
                Some(value) => {
                    expected.insert(key(i), value);
                }
                None => {
                    expected.remove(&key(i));
                }
            }
        }
        next.finish_received(&mut cursor);
        assert_records(&next, &expected);
        assert!(parent
            .iter()
            .enumerate()
            .all(|(i, (k, v))| *k == key(i as u32 * 2) && *v == i as u32));
        for k in expected.keys() {
            next.edit_received(&mut cursor, *k, None);
        }
        next.finish_received(&mut cursor);
        assert_records(&next, &BTreeMap::new());
    }

    #[test]
    fn received_funding_pages_preserve_owned_extra_values_and_untouched_pages() {
        let parent = (0..129_u32)
            .map(|i| (key(i), vec![(7, u128::from(i)), (11, u128::from(i) + 1)]))
            .collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let untouched = parent.pages.back().unwrap().0.clone();
        let mut cursor = ReceivedEditCursor::default();
        for i in 2..7 {
            next.edit_received(&mut cursor, key(i), Some(vec![(23, u128::from(i) + 100)]));
        }
        next.finish_received(&mut cursor);
        assert!(Arc::ptr_eq(&untouched, &next.pages.back().unwrap().0));
        for i in 0..129 {
            assert_eq!(
                parent.get(&key(i)).unwrap(),
                &vec![(7, u128::from(i)), (11, u128::from(i) + 1)]
            );
            assert_eq!(
                next.get(&key(i)).unwrap(),
                &if (2..7).contains(&i) {
                    vec![(23, u128::from(i) + 100)]
                } else {
                    vec![(7, u128::from(i)), (11, u128::from(i) + 1)]
                }
            );
        }
    }

    #[test]
    fn dense_edit_cursor_does_not_repeat_directory_or_page_searches() {
        const COUNT: u32 = 10_000;
        let parent = (0..COUNT).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut cursor = 0;
        SEARCH_WORK.with(|work| work.set([0; 3]));
        for i in 0..COUNT {
            assert_eq!(next.edit_sorted(&mut cursor, key(i), Some(i + COUNT)), Some(i));
        }
        let [directory_searches, page_searches, comparisons] =
            SEARCH_WORK.with(std::cell::Cell::get);
        assert!(directory_searches <= 1, "dense directory searches: {directory_searches}");
        assert!(page_searches <= 1, "dense page searches: {page_searches}");
        assert!(comparisons <= COUNT as usize + 32, "dense comparisons: {comparisons}");
        assert!(parent
            .iter()
            .enumerate()
            .all(|(i, (k, value))| *k == key(i as u32) && *value == i as u32));
        assert!(next
            .iter()
            .enumerate()
            .all(|(i, (k, value))| *k == key(i as u32) && *value == i as u32 + COUNT));
    }

    #[test]
    fn forward_page_seek_matches_full_search_even_with_stale_hints() {
        let records = (0..4096).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
        for start in [0, 1, 7, 32, 63, 64, 65, usize::MAX] {
            for i in (0..8200).step_by(7) {
                assert_eq!(records.page_index_from(&key(i), start), records.page_index(&key(i)));
            }
        }
        let empty = AccountRecords::<u32>::new();
        for start in [0, 1, usize::MAX] {
            assert_eq!(empty.page_index_from(&key(1), start), 0);
        }
    }

    #[test]
    fn ordered_reads_preserve_values_and_bound_directory_work() {
        let records = (0..262_144_u32).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
        let keys = (1024..1536_u32).map(|i| key(i * 128)).collect::<Vec<_>>();
        SEARCH_WORK.with(|work| work.set([0; 3]));
        let expected = keys.iter().map(|key| records.get(key).unwrap()).collect::<Vec<_>>();
        let baseline = SEARCH_WORK.with(std::cell::Cell::get);
        SEARCH_WORK.with(|work| work.set([0; 3]));
        let mut hint = None;
        for (key, value) in keys.iter().zip(expected) {
            assert!(std::ptr::eq(records.get_from(key, &mut hint).unwrap(), value));
        }
        let actual = SEARCH_WORK.with(std::cell::Cell::get);
        assert_eq!(actual[0], keys.len());
        assert!(actual[2] < baseline[2] / 2, "{actual:?} versus {baseline:?}");
        for value in [0, 1, 64, 524_288, u32::MAX, 65, 64, 0] {
            let key = key(value);
            assert_eq!(records.get_from(&key, &mut hint), records.get(&key));
        }
        hint = Some(usize::MAX);
        assert_eq!(records.get_from(&key(64), &mut hint), records.get(&key(64)));
        let empty = AccountRecords::<u32>::new();
        assert_eq!(empty.get_from(&key(64), &mut hint), None);
    }

    #[test]
    fn forward_page_seek_work_is_bounded_by_the_gap() {
        let records = (0..65_536).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        for start in [0, 100, 500, 1020] {
            let target = start + 2;
            let k = key((target * PAGE_CAPACITY + 7) as u32);
            SEARCH_WORK.with(|work| work.set([0; 3]));
            assert_eq!(records.page_index_from(&k, start), target);
            let [directory, page, comparisons] = SEARCH_WORK.with(std::cell::Cell::get);
            assert_eq!([directory, page], [1, 0]);
            assert!(comparisons <= 6, "forward gap re-searched the whole directory: {comparisons}");
        }
    }

    #[test]
    fn sparse_and_backward_edits_seek_without_scanning_untouched_records() {
        let parent = (0..10_000).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut expected =
            parent.iter().map(|(key, value)| (*key, *value)).collect::<BTreeMap<_, _>>();
        let edits = [
            (9_999, Some(20_000)),
            (3, None),
            (8_192, Some(20_001)),
            (65_535, None),
            (64, Some(20_002)),
            (64, Some(20_003)),
            (10_001, Some(20_004)),
            (0, None),
        ];
        let mut cursor = 0;
        SEARCH_WORK.with(|work| work.set([0; 3]));
        for (i, value) in edits {
            let previous = match value {
                Some(value) => expected.insert(key(i), value),
                None => expected.remove(&key(i)),
            };
            assert_eq!(next.edit_sorted(&mut cursor, key(i), value), previous);
        }
        let [directory_searches, page_searches, comparisons] =
            SEARCH_WORK.with(std::cell::Cell::get);
        assert!(directory_searches <= edits.len());
        assert!(page_searches <= edits.len());
        assert!(comparisons <= edits.len() * 32, "sparse comparisons: {comparisons}");
        assert_records(&next, &expected);
        assert!(parent.iter().enumerate().all(|(i, (_, value))| *value == i as u32));
    }

    #[test]
    fn cursor_creates_and_deletes_across_page_splits_and_empty_tables() {
        let parent = (0..256).map(|i| (key(i * 2), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut expected =
            parent.iter().map(|(key, value)| (*key, *value)).collect::<BTreeMap<_, _>>();
        let mut cursor = 0;
        for i in 0..512 {
            assert_eq!(
                next.edit_sorted(&mut cursor, key(i), Some(i + 1_000)),
                expected.insert(key(i), i + 1_000)
            );
            assert_records(&next, &expected);
        }
        cursor = 0;
        for i in 0..512 {
            assert_eq!(next.edit_sorted(&mut cursor, key(i), None), expected.remove(&key(i)));
            assert_records(&next, &expected);
        }
        assert!(next.pages.is_empty());
        assert_eq!(next.edit_sorted(&mut cursor, key(600), None), None);
        assert_eq!(next.edit_sorted(&mut cursor, key(600), Some(7)), None);
        assert_eq!(next.edit_sorted(&mut cursor, key(600), None), Some(7));
        assert_eq!(next.edit_sorted(&mut cursor, key(1), Some(9)), None);
        assert_records(&next, &BTreeMap::from([(key(1), 9)]));
        assert!(parent
            .iter()
            .enumerate()
            .all(|(i, (k, value))| *k == key(i as u32 * 2) && *value == i as u32));
    }

    #[test]
    fn independent_range_cursors_preserve_parent_at_sparse_and_empty_boundaries() {
        let parent = (0..256).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        for boundary in [0, 1, 63, 64, 65, 255, 256, 257] {
            let mut left = parent.clone();
            let mut right = left.split_off(&key(boundary));
            let mut left_cursor = 0;
            let mut right_cursor = 0;
            let mut expected = BTreeMap::new();
            for i in 0..256 {
                let value = (i % 4 != 0).then_some(i + 1_000);
                let (records, cursor) = if i < boundary {
                    (&mut left, &mut left_cursor)
                } else {
                    (&mut right, &mut right_cursor)
                };
                assert_eq!(records.edit_sorted(cursor, key(i), value), Some(i));
                if let Some(value) = value {
                    expected.insert(key(i), value);
                }
            }
            left.append(right);
            assert_records(&left, &expected);
            assert!(parent.iter().enumerate().all(|(i, (_, value))| *value == i as u32));
        }
    }

    #[test]
    fn split_update_join_shares_untouched_records_and_preserves_parent() {
        let copies = Arc::new(AtomicUsize::new(0));
        let parent = (0..4096)
            .map(|i| (key(i), Value(i as usize, copies.clone())))
            .collect::<AccountRecords<_>>();
        copies.store(0, Ordering::Relaxed);
        let mut left = parent.clone();
        let after_fork = copies.load(Ordering::Relaxed);
        let mut right = left.split_off(&key(2048));
        let after_split = copies.load(Ordering::Relaxed);
        left.insert(key(17), Value(9000, copies.clone()));
        let after_replace = copies.load(Ordering::Relaxed);
        right.remove(&key(3000));
        let after_delete = copies.load(Ordering::Relaxed);
        left.append(right);
        assert!(copies.load(Ordering::Relaxed) < 512,
            "must not rebuild 4096 records: fork={after_fork} split={after_split} replace={after_replace} delete={after_delete} joined={}",
            copies.load(Ordering::Relaxed));
        assert_eq!(parent.len(), 4096);
        assert_eq!(parent.get(&key(17)).unwrap().0, 17);
        assert_eq!(parent.get(&key(3000)).unwrap().0, 3000);
        assert_eq!(left.len(), 4095);
        assert_eq!(left.get(&key(17)).unwrap().0, 9000);
        assert!(left.get(&key(3000)).is_none());
        assert!(left.keys().copied().collect::<Vec<_>>().windows(2).all(|p| p[0] < p[1]));
        assert_eq!(left.range_from(key(4090)).count(), 6);
    }

    #[test]
    fn aligned_split_and_join_move_page_handles_without_cloning_values() {
        let copies = Arc::new(AtomicUsize::new(0));
        let parent = (0..4096)
            .map(|i| (key(i), Value(i as usize, copies.clone())))
            .collect::<AccountRecords<_>>();
        let mut left = parent.clone();
        copies.store(0, Ordering::Relaxed);
        let right = left.split_off(&key(2048));
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        assert!(Arc::ptr_eq(&right.pages[0].0, &parent.pages[32].0));
        left.append(right);
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        assert!(left
            .pages
            .iter()
            .zip(parent.pages.iter())
            .all(|(actual, original)| Arc::ptr_eq(&actual.0, &original.0)));
        assert_eq!(left.len(), parent.len());
        assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
    }

    #[test]
    fn missing_remove_keeps_shared_pages_and_replacements_detach_only_once() {
        let copies = Arc::new(AtomicUsize::new(0));
        let parent = (0..192)
            .map(|i| (key(i * 2), Value(i as usize, copies.clone())))
            .collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        copies.store(0, Ordering::Relaxed);
        assert!(next.remove(&key(3)).is_none());
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        assert!(next
            .pages
            .iter()
            .zip(parent.pages.iter())
            .all(|(actual, original)| Arc::ptr_eq(&actual.0, &original.0)));

        next.insert(key(2), Value(9000, copies.clone()));
        assert_eq!(copies.load(Ordering::Relaxed), PAGE_CAPACITY);
        assert!(!Arc::ptr_eq(&next.pages[0].0, &parent.pages[0].0));
        let page_owner = Arc::as_ptr(&next.pages[0].0);
        let page_buffer = next.pages[0].as_ptr();
        let mut cursor = 0;
        next.edit_sorted(&mut cursor, key(4), Some(Value(9001, copies.clone())));
        assert_eq!(Arc::as_ptr(&next.pages[0].0), page_owner);
        assert_eq!(next.pages[0].as_ptr(), page_buffer);
        assert_eq!(copies.load(Ordering::Relaxed), PAGE_CAPACITY);
        assert!(next
            .pages
            .iter()
            .skip(1)
            .zip(parent.pages.iter().skip(1))
            .all(|(actual, original)| Arc::ptr_eq(&actual.0, &original.0)));
        assert_eq!(next.get(&key(2)).unwrap().0, 9000);
        assert_eq!(next.get(&key(4)).unwrap().0, 9001);
        assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
    }

    #[test]
    fn unaligned_split_and_join_share_the_boundary_page_without_value_copies() {
        let copies = Arc::new(AtomicUsize::new(0));
        let parent = (0..4096)
            .map(|i| (key(i), Value(i as usize, copies.clone())))
            .collect::<AccountRecords<_>>();
        let mut left = parent.clone();
        copies.store(0, Ordering::Relaxed);
        let right = left.split_off(&key(2053));
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        assert_eq!(left.len(), 2053);
        assert_eq!(right.len(), 4096 - 2053);
        left.append(right);
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        assert!(left
            .pages
            .iter()
            .zip(parent.pages.iter())
            .all(|(actual, original)| Arc::ptr_eq(&actual.0, &original.0)));
        assert_eq!(left.pages.len(), parent.pages.len());
        assert_eq!(left.len(), parent.len());
        assert!(left.iter().enumerate().all(|(i, (_, value))| value.0 == i));
        assert!(parent.iter().enumerate().all(|(i, (_, value))| value.0 == i));
    }

    #[test]
    fn shared_pages_preserve_borrowed_reverse_range_and_owned_iteration() {
        let expected = (0..257).map(|i| (key(i), i)).collect::<Vec<_>>();
        let parent = expected.iter().copied().collect::<AccountRecords<_>>();
        assert_eq!(parent.clone().into_iter().collect::<Vec<_>>(), expected);
        assert_eq!(
            parent.iter().rev().map(|(key, value)| (*key, *value)).collect::<Vec<_>>(),
            expected.iter().rev().copied().collect::<Vec<_>>()
        );
        for start in [0, 1, 63, 64, 65, 256, 257, 258] {
            assert_eq!(
                parent.range_from(key(start)).copied().collect::<Vec<_>>(),
                expected
                    .iter()
                    .copied()
                    .filter(|(key, _)| *key >= self::key(start))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(parent.iter().map(|(key, value)| (*key, *value)).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn final_page_capacity_stays_bounded_during_sparse_insert_split_and_append() {
        let parent = (0..192).map(|i| (key(i * 4), i)).collect::<AccountRecords<_>>();
        let mut next = parent.clone();
        let mut expected =
            parent.iter().map(|(key, value)| (*key, *value)).collect::<BTreeMap<_, _>>();
        let mut cursor = 0;
        for i in [1, 125, 253, 509, 513, 769] {
            let sibling = next.clone();
            let before = expected.clone();
            assert_eq!(next.edit_sorted(&mut cursor, key(i), Some(i)), expected.insert(key(i), i));
            assert_records(&next, &expected);
            assert_records(&sibling, &before);
            assert!(next.pages.iter().all(|page| page.0.capacity() <= PAGE_CAPACITY));
        }
        for boundary in [2, 126, 254, 510, 514, 770] {
            let mut left = next.clone();
            let right = left.split_off(&key(boundary));
            assert!(left.pages.iter().all(|page| page.0.capacity() <= PAGE_CAPACITY));
            assert!(right.pages.iter().all(|page| page.0.capacity() <= PAGE_CAPACITY));
            left.append(right);
            assert_records(&left, &expected);
            assert!(left.pages.iter().all(|page| page.0.capacity() <= PAGE_CAPACITY));
        }

        let left_parent = (0..33).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        let right_parent = (33..64).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        let mut joined = left_parent.clone();
        joined.append(right_parent.clone());
        assert_eq!(joined.pages.len(), 2);
        assert!(Arc::ptr_eq(&joined.pages[0].0, &left_parent.pages[0].0));
        assert!(Arc::ptr_eq(&joined.pages[1].0, &right_parent.pages[0].0));
        assert_eq!(joined.len(), PAGE_CAPACITY);
        assert!(joined.pages[0].0.capacity() <= PAGE_CAPACITY);
        assert!(joined.pages[1].0.capacity() <= PAGE_CAPACITY);
        assert_eq!(left_parent.len(), 33);
        assert_eq!(right_parent.len(), 31);
        assert_eq!(parent.len(), 192);
    }
}
