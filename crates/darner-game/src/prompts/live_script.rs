//! Append a layout listener to the icon movie's simple symbol constructors.
//! Existing AVM2 references keep their indices. Refuse a movie whose symbol
//! classes do not have the constructor shape we know how to extend.

use std::ops::Range;

pub(super) const CALL_PREFIX: [u32; 2] = [0x4441, 0x4B42];
pub(super) const CHILD: &str = "__darner_key_label";

#[derive(Clone)]
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let got = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(got)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn word(&mut self) -> Option<u32> {
        let mut value = 0;
        for shift in (0..=28).step_by(7) {
            let b = self.byte()?;
            if shift == 28 && b > 15 {
                return None;
            }
            value |= u32::from(b & 127) << shift;
            if b & 128 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn count(&mut self) -> Option<usize> {
        let n = usize::try_from(self.word()?).ok()?;
        (n <= self.bytes.len().checked_sub(self.at)?).then_some(n)
    }

    fn words(&mut self, n: usize) -> Option<()> {
        for _ in 0..n {
            self.word()?;
        }
        Some(())
    }

    fn traits(&mut self) -> Option<(Range<usize>, usize)> {
        let start = self.at;
        let n = self.count()?;
        let entries = self.at;
        for _ in 0..n {
            self.word()?;
            let kind = self.byte()?;
            self.words(2)?;
            match kind & 15 {
                0 | 6 => {
                    if self.word()? != 0 {
                        self.byte()?;
                    }
                }
                1..=5 => {}
                _ => return None,
            }
            if kind & 0x40 != 0 {
                let n = self.count()?;
                self.words(n)?;
            }
        }
        Some((start..entries, n))
    }

    fn tail(&self) -> &'a [u8] {
        &self.bytes[self.at..]
    }
}

fn u30(out: &mut Vec<u8>, mut n: usize) {
    loop {
        let low = (n & 127) as u8;
        n >>= 7;
        out.push(low | if n == 0 { 0 } else { 128 });
        if n == 0 {
            break;
        }
    }
}

fn words(out: &mut Vec<u8>, values: &[usize]) {
    for &value in values {
        u30(out, value);
    }
}

type Edit = (Range<usize>, Vec<u8>);

fn extend_pool(out: &mut Vec<Edit>, header: Range<usize>, at: usize, n: usize, extra: Vec<u8>) {
    let mut count = Vec::new();
    u30(&mut count, n);
    out.push((header, count));
    out.push((at..at, extra));
}

/// The original, bare `super()` symbol constructor.
const SIMPLE_CTOR: [u8; 6] = [0xD0, 0x30, 0xD0, 0x49, 0, 0x47];
const METHODS: [&str; 4] = ["__darner_refresh", "__darner_tick", "__darner_attach", "__darner_added"];

struct Names {
    refresh: usize,
    tick: usize,
    init: usize,
    added: usize,
    get_child: usize,
    external: usize,
    call: usize,
    frame: usize,
    go: usize,
    stop: usize,
    target: usize,
    stage: usize,
    add: usize,
    remove: usize,
    child_text: usize,
    tick_event: usize,
    added_event: usize,
}

fn name_pools(r: &mut Reader<'_>, edits: &mut Vec<Edit>) -> Option<(Names, Vec<Option<Vec<u8>>>)> {
    // Ints and uints use packed U32, then doubles.
    for _ in 0..2 {
        let n = r.count()?;
        r.words(n.saturating_sub(1))?;
    }
    let n = r.count()?;
    r.take(n.saturating_sub(1).checked_mul(8)?)?;
    let start = r.at;
    let mut n = r.count()?.max(1);
    let strings_header = start..r.at;
    let mut strings = vec![&b""[..]];
    for _ in 1..n {
        let len = r.count()?;
        strings.push(r.take(len)?);
    }
    if METHODS.iter().any(|method| strings.contains(&method.as_bytes())) {
        return None;
    }
    let mut strings_extra = Vec::new();
    let mut string = |name: &str| {
        if let Some(index) = strings.iter().enumerate().skip(1)
            .find_map(|(i, &value)| (value == name.as_bytes()).then_some(i))
        {
            return index;
        }
        let index = n;
        n += 1;
        u30(&mut strings_extra, name.len());
        strings_extra.extend_from_slice(name.as_bytes());
        index
    };
    let child_text = string(CHILD);
    let tick_event = string("enterFrame");
    let added_event = string("addedToStage");

    let strings_end = r.at;
    let start = r.at;
    let mut ns_count = r.count()?.max(1);
    let ns_header = start..r.at;
    let mut namespaces = vec![(0, 0)];
    for _ in 1..ns_count {
        namespaces.push((r.byte()?, usize::try_from(r.word()?).ok()?));
    }
    let mut ns_extra = Vec::new();
    let mut package = |name: &str| {
        if let Some(index) = namespaces.iter().position(|&(kind, text)| {
            kind == 0x16 && strings.get(text).is_some_and(|&value| value == name.as_bytes())
        }) {
            return index;
        }
        let index = ns_count;
        ns_count += 1;
        ns_extra.push(0x16);
        u30(&mut ns_extra, string(name));
        index
    };
    let public = package("");
    let external = package("flash.external");
    extend_pool(edits, ns_header, r.at, ns_count, ns_extra);
    let sets = r.count()?;
    for _ in 1..sets {
        let entries = r.count()?;
        r.words(entries)?;
    }

    let start = r.at;
    let mut names_n = r.count()?.max(1);
    let header = start..r.at;
    let mut originals = vec![None];
    let mut qualified = Vec::new();
    for i in 1..names_n {
        let kind = r.byte()?;
        let name = match kind {
            7 | 0x0D => {
                let ns = usize::try_from(r.word()?).ok()?;
                let name = usize::try_from(r.word()?).ok()?;
                let local = strings.get(name)?;
                if kind == 7 {
                    qualified.push((ns, *local, i));
                }
                let mut full = strings.get(namespaces.get(ns)?.1)?.to_vec();
                if !full.is_empty() {
                    full.push(b'.');
                }
                full.extend_from_slice(strings.get(name)?);
                Some(full)
            }
            0x0F | 0x10 | 0x1B | 0x1C => { r.word()?; None }
            0x11 | 0x12 => None,
            0x09 | 0x0E => { r.words(2)?; None }
            0x1D => { r.word()?; let n = r.count()?; r.words(n)?; None }
            _ => return None,
        };
        originals.push(name);
    }
    let mut extra = Vec::new();
    let mut name = |ns, text: &str| {
        if let Some(index) = qualified.iter().find_map(|&(package, local, id)| {
            (package == ns && local == text.as_bytes()).then_some(id)
        }) {
            return index;
        }
        let id = names_n;
        names_n += 1;
        extra.push(7); // QName
        words(&mut extra, &[ns, string(text)]);
        id
    };
    let names = Names {
        refresh: name(public, METHODS[0]),
        tick: name(public, METHODS[1]),
        init: name(public, METHODS[2]),
        added: name(public, METHODS[3]),
        get_child: name(public, "getChildByName"),
        external: name(external, "ExternalInterface"),
        call: name(public, "call"),
        frame: name(public, "currentFrame"),
        go: name(public, "gotoAndStop"),
        stop: name(public, "stop"),
        target: name(public, "currentTarget"),
        stage: name(public, "stage"),
        add: name(public, "addEventListener"),
        remove: name(public, "removeEventListener"),
        child_text, tick_event, added_event,
    };
    extend_pool(edits, strings_header, strings_end, n, strings_extra);
    extend_pool(edits, header, r.at, names_n, extra);
    Some((names, originals))
}

struct Code(Vec<u8>);

impl Code {
    fn method() -> Self {
        Self(vec![0xD0, 0x30]) // getlocal0; pushscope
    }

    fn op(&mut self, op: u8, args: &[usize]) {
        self.0.push(op);
        words(&mut self.0, args);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn branch(&mut self, op: u8) -> usize {
        self.bytes(&[op, 0, 0, 0]);
        self.0.len()
    }

    fn land(&mut self, after: usize) {
        let offset = self.0.len() - after; // forward-only, within our small methods
        self.0[after - 3..after].copy_from_slice(&offset.to_le_bytes()[..3]);
    }

    fn body(mut self, out: &mut Vec<u8>, method: usize, locals: usize, scope: usize, start: usize) {
        self.bytes(&[0x47]); // returnvoid
        let handler = self.0.len();
        self.bytes(&[0x29, 0x47]); // drop the exception, return
        words(out, &[method, 4, locals, scope, scope + 1, self.0.len()]);
        out.extend(self.0);
        words(out, &[1, start, handler, handler, 0, 0, 0]);
    }
}

fn methods(n: &Names, start: usize, scope: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut a = Code::method();
    // Refresh(icon): get the named MovieClip and stop on the requested frame.
    a.op(0x60, &[n.external]);
    for key in CALL_PREFIX {
        a.op(0x25, &[key as usize]);
    }
    a.op(0x46, &[n.call, 2]);
    a.bytes(&[0xD7, 0xD3]);
    let inactive = a.branch(0x12);
    a.bytes(&[0xD1]);
    a.op(0x2C, &[n.child_text]);
    a.op(0x46, &[n.get_child, 1]);
    a.bytes(&[0xD6, 0xD2]);
    let missing = a.branch(0x12);
    a.bytes(&[0xD2]);
    a.op(0x4F, &[n.stop, 0]);
    a.bytes(&[0xD2]);
    a.op(0x66, &[n.frame]);
    a.bytes(&[0xD3]);
    let same = a.branch(0x13);
    a.bytes(&[0xD2, 0xD3]);
    a.op(0x4F, &[n.go, 1]);
    for branch in [missing, inactive, same] {
        a.land(branch);
    }
    a.body(&mut out, start, 4, scope, 0);

    let listener = |a: &mut Code, local, event, handler, which| {
        a.bytes(&[local]);
        a.op(0x2C, &[event]);
        a.bytes(&[0xD0]);
        a.op(0x66, &[handler]);
        a.op(0x4F, &[which, 2]);
    };
    // Tick(event): leave the frame broadcaster when detached. Reattach on
    // addedToStage if this title reuses the same icon instance.
    let mut a = Code::method();
    a.bytes(&[0xD1]);
    a.op(0x66, &[n.target]);
    a.bytes(&[0xD6, 0xD2]);
    a.op(0x66, &[n.stage]);
    let on_stage = a.branch(0x11);
    listener(&mut a, 0xD2, n.tick_event, n.tick, n.remove);
    listener(&mut a, 0xD2, n.added_event, n.added, n.add);
    a.bytes(&[0x47]);
    a.land(on_stage);
    a.bytes(&[0xD0, 0xD2]);
    a.op(0x4F, &[n.refresh, 1]);
    a.body(&mut out, start + 1, 3, scope, 0);

    let mut a = Code::method();
    a.bytes(&[0xD0, 0xD1]);
    a.op(0x4F, &[n.refresh, 1]);
    listener(&mut a, 0xD1, n.tick_event, n.tick, n.add);
    a.body(&mut out, start + 2, 2, scope, 0);

    let mut a = Code::method();
    a.bytes(&[0xD1]);
    a.op(0x66, &[n.target]);
    a.bytes(&[0xD6]);
    listener(&mut a, 0xD2, n.added_event, n.added, n.remove);
    a.bytes(&[0xD0, 0xD2]);
    a.op(0x4F, &[n.init, 1]);
    a.body(&mut out, start + 3, 3, scope, 0);
    out
}

/// Rewrite the DoABC body, preserving the movie's other scripts and metadata.
pub(super) fn attach(tag: &[u8], root: &[u8], icons: &[&[u8]]) -> Option<Vec<u8>> {
    let abc = 5 + tag.get(4..)?.iter().position(|&c| c == 0)?;
    let bytes = tag.get(abc..)?;
    let mut r = Reader { bytes, at: 0 };
    if r.take(4)? != [16, 0, 46, 0] {
        return None;
    }
    let mut edits = Vec::new();
    let (names, originals) = name_pools(&mut r, &mut edits)?;
    let start = r.at;
    let method_count = r.count()?;
    let header = start..r.at;
    for _ in 0..method_count {
        let params = r.count()?;
        r.words(params.checked_add(2)?)?;
        let flags = r.byte()?;
        if flags & 8 != 0 {
            for _ in 0..r.count()? {
                r.word()?;
                r.byte()?;
            }
        }
        if flags & 0x80 != 0 {
            r.words(params)?;
        }
    }
    let mut method_info = Vec::new();
    for _ in 0..4 {
        method_info.extend([1, 0, 0, 0, 0]); // one untyped argument; no flags
    }
    extend_pool(&mut edits, header, r.at, method_count + 4, method_info);
    for _ in 0..r.count()? {
        r.word()?;
        let n = r.count()?;
        r.words(n.checked_mul(2)?)?;
    }
    let classes = r.count()?;
    let mut document = None;
    let mut ctors = Vec::new();
    for class in 0..classes {
        let name = usize::try_from(r.word()?).ok()?;
        r.word()?;
        if r.byte()? & 8 != 0 {
            r.word()?;
        }
        let n = r.count()?;
        r.words(n)?;
        let init = r.word()?;
        r.traits()?;
        if let Some(name_bytes) = originals.get(name)?.as_deref() {
            if name_bytes == root {
                if document.replace((class, name)).is_some() {
                    return None;
                }
            } else if icons.contains(&name_bytes) {
                ctors.push(init);
            }
        }
    }
    if ctors.len() != icons.len() || ctors.is_empty() {
        return None;
    }
    let (root_class, root_name) = document?;
    let mut class_init = None;
    for i in 0..classes {
        let init = r.word()?;
        let (header, n) = r.traits()?;
        if i == root_class {
            class_init = Some(init);
            let mut extra = Vec::new();
            for (i, name) in [names.refresh, names.tick, names.init, names.added].into_iter().enumerate() {
                u30(&mut extra, name);
                extra.push(1); // method trait
                words(&mut extra, &[0, method_count + i]);
            }
            extend_pool(&mut edits, header, r.at, n + 4, extra);
        }
    }
    for _ in 0..r.count()? {
        r.word()?;
        r.traits()?;
    }
    let start = r.at;
    let body_count = r.count()?;
    let header = start..r.at;
    let mut scope = None;
    let mut replaced = 0;
    for _ in 0..body_count {
        let start = r.at;
        let method = r.word()?;
        r.words(2)?;
        let init_scope = usize::try_from(r.word()?).ok()?;
        r.word()?;
        let n = r.count()?;
        let code = r.take(n)?;
        let exceptions = r.count()?;
        r.words(exceptions.checked_mul(5)?)?;
        let (_, traits) = r.traits()?;
        if class_init == Some(method) {
            scope = Some(init_scope);
        }
        if ctors.contains(&method) {
            if code != SIMPLE_CTOR || exceptions != 0 || traits != 0 {
                return None;
            }
            let mut a = Code(SIMPLE_CTOR[..5].to_vec());
            a.op(0x60, &[root_name]);
            a.bytes(&[0xD0]);
            a.op(0x4F, &[names.init, 1]);
            let mut body = Vec::new();
            a.body(&mut body, usize::try_from(method).ok()?, 1, init_scope, 5);
            edits.push((start..r.at, body));
            replaced += 1;
        }
    }
    if !r.tail().is_empty() || replaced != ctors.len() {
        return None;
    }
    extend_pool(&mut edits, header, r.at, body_count + 4, methods(&names, method_count, scope?));
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = tag[..abc].to_vec();
    let mut copied = 0;
    for (at, data) in edits {
        out.extend_from_slice(bytes.get(copied..at.start)?);
        out.extend(data);
        copied = at.end;
    }
    out.extend_from_slice(bytes.get(copied..)?);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unrelated document class, a still icon class and two constructors.
    fn fixture(ctor: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 0, 0, 16, 0, 46, 0];
        words(&mut out, &[0, 0, 0, 5]); // constant pools through the string count
        for value in ["", "FixtureRoot", "FixtureKey", "MovieClip"] {
            u30(&mut out, value.len());
            out.extend(value.as_bytes());
        }
        words(&mut out, &[2, 0x16, 1, 0, 4]); // public namespace, no sets
        for string in 2..=4 {
            words(&mut out, &[7, 1, string]);
        }
        words(&mut out, &[4]); // method signatures
        out.extend([0; 16]);
        words(&mut out, &[0, 2]); // metadata, classes
        words(&mut out, &[1, 3, 0, 0, 0, 0, 2, 3, 0, 0, 2, 0]); // instance records
        words(&mut out, &[1, 0, 3, 0, 0, 4]); // class records, no scripts, four bodies
        for (i, code) in [SIMPLE_CTOR.as_slice(), &[0x47], ctor, &[0x47]].into_iter().enumerate() {
            words(&mut out, &[i, 1, 1, 0, 1, code.len()]);
            out.extend(code);
            words(&mut out, &[0, 0]);
        }
        out
    }

    #[test]
    fn extends_a_plain_icon_constructor_without_moving_existing_pool_indices() {
        let abc = fixture(&SIMPLE_CTOR);
        let patched = attach(&abc, b"FixtureRoot", &[b"FixtureKey"]).unwrap();
        assert_eq!(patched[..9], abc[..9]);
        for method in METHODS {
            assert!(patched.windows(method.len()).any(|window| window == method.as_bytes()));
        }
        assert_eq!(patched.windows(SIMPLE_CTOR.len()).filter(|&b| b == SIMPLE_CTOR).count(), 1);
        assert!(attach(&patched, b"FixtureRoot", &[b"FixtureKey"]).is_none());
    }

    #[test]
    fn leaves_unknown_and_truncated_scripts_alone() {
        let abc = fixture(&[0xD0, 0x30, 0x47]);
        assert!(attach(&abc, b"FixtureRoot", &[b"FixtureKey"]).is_none());
        let abc = fixture(&SIMPLE_CTOR);
        assert!(attach(&abc, b"OtherRoot", &[b"FixtureKey"]).is_none());
        for end in 0..abc.len() {
            assert!(attach(&abc[..end], b"FixtureRoot", &[b"FixtureKey"]).is_none(), "prefix {end}");
        }
    }
}
