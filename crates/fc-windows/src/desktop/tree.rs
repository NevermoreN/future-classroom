//! True premultiplied subtree groups. Only root groups own HWNDs. Leaf DIBs
//! cache raw primitives; group opacity is applied after their combined subtree.
//! All application RGBA storage, including simultaneous scratch capacities, is
//! charged to the same 16 MiB admission budget before any allocation.
use super::*;
use fc_presentation::scene::{SceneNodeKey, ScenePaintTree};

pub struct DesktopPreview {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
    pub source_work: Rect,
    pub scale_x: f32,
    pub scale_y: f32,
}
pub(super) struct TreeRenderer {
    pub(super) tree: ScenePaintTree,
    original_cards: Vec<SceneCard>,
    tone: TextTone,
    system_ink: Option<Rgb>,
    unverified: bool,
    pub(super) card_count: usize,
    card_nodes: Vec<Option<usize>>,
    child_nodes: Vec<Vec<usize>>,
    groups: Vec<Group>,
    backgrounds: Vec<Option<Surface>>,
    special: Vec<usize>,
    lesson_control: Option<fc_presentation::scene::LessonControlContent>,
    base_bytes: u64,
    scratch_peak: u64,
}
struct Group {
    node: usize,
    node_indices: Vec<usize>,
    input: InputStrip,
    dirty: Option<RECT>,
    scratch_targets: Vec<HitTarget>,
}
impl TreeRenderer {
    pub(super) fn clear_input(&self) {
        for group in &self.groups {
            group.input.clear_input();
        }
    }
    pub(super) fn hide(&self) {
        for g in &self.groups {
            g.input.hide();
        }
    }
    fn fixed_public_group(&self, group: &Group) -> bool {
        let mut has_card = false;
        for (index, node) in self.tree.nodes.iter().enumerate() {
            if !descendant(&self.tree, index, group.node) {
                continue;
            }
            if node.key.scope != fc_domain::layout::LayoutScope::Public {
                return false;
            }
            if let Some(index) = node.card_index {
                has_card = true;
                if !self.original_cards.get(index).is_some_and(|card| {
                    matches!(
                        card.kind,
                        ComponentKind::Clock
                            | ComponentKind::Date
                            | ComponentKind::Schedule
                            | ComponentKind::DateCountdown
                            | ComponentKind::Homework
                            | ComponentKind::Reminder
                    ) && !matches!(card.content, CardContent::LessonControl { .. })
                }) {
                    return false;
                }
            }
        }
        has_card
    }
    pub(super) fn hide_lesson_content(&self) {
        for group in &self.groups {
            group.input.clear_input();
            if !self.fixed_public_group(group) {
                group.input.surface.window.hide();
            }
        }
    }
}
pub(super) fn retain_lesson_windows(renderer: &mut DesktopRenderer) {
    if !renderer.lesson_transition {
        return;
    }
    if let Some(mut tree) = renderer.tree.take() {
        let retained: Vec<_> = tree
            .groups
            .iter()
            .map(|group| tree.fixed_public_group(group))
            .collect();
        for (group, fixed) in tree.groups.drain(..).zip(retained) {
            group.input.clear_input();
            // Only already visible owners may bridge one replacement. The
            // validated tree admits at most 128 groups, with no retained DIBs.
            if fixed
                && renderer.retained_windows.len() < 128
                && unsafe { IsWindowVisible(group.input.surface.window.0) }.as_bool()
            {
                let InputStrip { surface, state } = group.input;
                renderer.retained_windows.push(RetainedDesktopWindow {
                    key: tree.tree.nodes[group.node].key,
                    rect: surface.rect,
                    window: surface.window,
                    state,
                });
            }
        }
    }
}

/// Keep visible root layers alive while a normal scene replacement is built.
/// The new tree reuses matching HWNDs and publishes its pixels before any old
/// unmatched layer is hidden. This removes the blank frame caused by hiding a
/// complete desktop before the replacement scene has finished composing.
pub(super) fn retain_visible_windows(renderer: &mut DesktopRenderer) {
    let Some(mut tree) = renderer.tree.take() else {
        return;
    };
    for group in tree.groups.drain(..) {
        group.input.clear_input();
        if renderer.retained_windows.len() >= 128
            || !unsafe { IsWindowVisible(group.input.surface.window.0) }.as_bool()
        {
            continue;
        }
        let InputStrip { surface, state } = group.input;
        renderer.retained_windows.push(RetainedDesktopWindow {
            key: tree.tree.nodes[group.node].key,
            rect: surface.rect,
            window: surface.window,
            state,
        });
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
impl Area {
    fn rect(r: Rect) -> Self {
        Self {
            left: r.x.round() as i32,
            top: r.y.round() as i32,
            right: (r.x.round() as i32).saturating_add(r.width.ceil() as i32),
            bottom: (r.y.round() as i32).saturating_add(r.height.ceil() as i32),
        }
    }
    fn clip(r: Rect) -> Self {
        Self {
            left: r.x.ceil() as i32,
            top: r.y.ceil() as i32,
            right: (r.x + r.width).floor() as i32,
            bottom: (r.y + r.height).floor() as i32,
        }
    }
    fn intersection(self, b: Self) -> Self {
        Self {
            left: self.left.max(b.left),
            top: self.top.max(b.top),
            right: self.right.min(b.right),
            bottom: self.bottom.min(b.bottom),
        }
    }
    fn empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
    fn width(self) -> usize {
        (i64::from(self.right) - i64::from(self.left)).max(0) as usize
    }
    fn height(self) -> usize {
        (i64::from(self.bottom) - i64::from(self.top)).max(0) as usize
    }
    fn bytes(self) -> Result<u64> {
        (self.width() as u64)
            .checked_mul(self.height() as u64)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))
    }
    fn logical(self) -> Rect {
        Rect {
            x: self.left as f32,
            y: self.top as f32,
            width: self.width() as f32,
            height: self.height() as f32,
        }
    }
    fn union(self, b: Self) -> Self {
        if self.empty() {
            return b;
        }
        if b.empty() {
            return self;
        }
        Self {
            left: self.left.min(b.left),
            top: self.top.min(b.top),
            right: self.right.max(b.right),
            bottom: self.bottom.max(b.bottom),
        }
    }
}
fn oom() -> Error {
    Error::from_hresult(E_OUTOFMEMORY)
}
fn invalid() -> Error {
    Error::from_hresult(E_INVALIDARG)
}
struct Budget {
    base: u64,
    live: u64,
    peak: u64,
}
impl Budget {
    fn reserve(&mut self, n: u64) -> Result<()> {
        let live = self.live.checked_add(n).ok_or_else(oom)?;
        if self.base.checked_add(live).is_none_or(|v| v > DIB_BUDGET) {
            return Err(oom());
        }
        self.live = live;
        self.peak = self.peak.max(live);
        Ok(())
    }
}
fn charge(total: &mut u64, r: Rect) -> Result<()> {
    *total = total
        .checked_add(surface_bytes(r)?)
        .filter(|v| *v <= DIB_BUDGET)
        .ok_or_else(oom)?;
    Ok(())
}
fn headless(rect: Rect) -> Result<Surface> {
    let mut dib = Dib::new(rect.width.ceil() as i32, rect.height.ceil() as i32)?;
    dib.pixels_mut().fill(0);
    Ok(Surface {
        window: NativeWindow(HWND::default()),
        dib,
        rect,
        dirty: true,
    })
}
fn state() -> Box<InputState> {
    Box::new(InputState {
        context: RefCell::new(None),
        targets: RefCell::new(Vec::new()),
        layout_epoch: Cell::new(0),
        pressed: Cell::new(None),
        hovered: Cell::new(None),
        turns: RefCell::new(VecDeque::with_capacity(2)),
    })
}
fn headless_input(rect: Rect) -> Result<InputStrip> {
    Ok(InputStrip {
        surface: headless(rect)?,
        state: state(),
    })
}
pub(super) fn render_reserve(card: &Card) -> Result<u64> {
    std::iter::once(&card.surface)
        .chain(card.dynamic.iter())
        .chain(card.input.iter().map(|i| &i.surface))
        .map(|s| surface_bytes(s.rect))
        .try_fold(0, |a, b| Ok(a.max(b?)))
}
fn make_card(
    renderer: &DesktopRenderer,
    card: &SceneCard,
    scene: &SceneSnapshot,
    headless_leaf: bool,
    manual_viewport: bool,
    total: &mut u64,
    max_dynamic_bytes: u64,
) -> Result<Card> {
    let frame_rect = card.rect;
    // A small user viewport crops an ordinary-sized offscreen source. Dynamic
    // clock insets and text measurement never receive negative dimensions.
    let padded = manual_viewport.then(|| {
        let mut source = card.clone();
        source.rect.width = source.rect.width.max(160.);
        source.rect.height = source.rect.height.max(160.);
        source
    });
    let card = padded.as_ref().unwrap_or(card);
    validate_card(card)?;
    let note = if card.kind == ComponentKind::Materials {
        scene
            .paint_tree
            .as_ref()
            .and_then(|t| fc_presentation::scene::profile_configuration_warning(t.selection_reason))
    } else {
        None
    };
    let body = prepare_content_with_note(
        &renderer.graphics,
        card,
        scene.public_calendar_unverified,
        note,
        manual_viewport,
    )?;
    let recess_regions = matches!(card.content, CardContent::Recess { .. })
        .then(|| recess_regions(&renderer.graphics, card, max_dynamic_bytes))
        .transpose()?;
    let dynamic_rect = match card.content {
        CardContent::Clock(clock) => Some(clock_dynamic_rect(card, clock)),
        CardContent::Recess { .. } => recess_regions.map(|r| r.digits),
        _ => None,
    };
    let input_rect = if matches!(
        card.content,
        CardContent::LessonControl {
            can_change: true,
            ..
        }
    ) {
        Some(Rect {
            x: card.rect.x + card.rect.width - 152.,
            y: card.rect.y + 8.,
            width: 144.,
            height: 40.,
        })
    } else if read_only_classroom(card) {
        None
    } else if matches!(&card.content,CardContent::Image(image) if image.total_pages>1)
        || matches!(&card.content,CardContent::Materials(list) if !list.rows.is_empty()||list.next_cursor.is_some()||body.pages.len()>1)
    {
        Some(card.rect)
    } else if matches!(card.content, CardContent::Materials(_)) {
        None
    } else if body.pages.len() > 1
        || card.kind == ComponentKind::Homework
            && (card.page.offset > 0
                || card.page.offset.saturating_add(card.page.shown) < card.page.total)
    {
        Some(Rect {
            x: card.rect.x + card.rect.width - 86.,
            y: card.rect.y + 8.,
            width: 72.,
            height: 24.,
        })
    } else {
        None
    };
    let static_rect = recess_regions.map_or(card.rect, |r| r.heading);
    for r in std::iter::once(static_rect)
        .chain(dynamic_rect)
        .chain(input_rect)
    {
        charge(total, r)?;
    }
    let backdrop =
        if matches!(card.content, CardContent::Recess { .. }) && card.component_alpha > 0. {
            let excluded: Vec<_> = std::iter::once(static_rect).chain(dynamic_rect).collect();
            Some(Backdrop::new_partitioned(
                &renderer.class,
                card.rect,
                card.surface_alpha,
                card.edge_alpha,
                card.component_alpha,
                &excluded,
            )?)
        } else {
            None
        };
    let surface = if headless_leaf {
        headless(static_rect)?
    } else {
        renderer.surface(static_rect)?
    };
    let dynamic = dynamic_rect
        .map(|r| {
            if headless_leaf {
                headless(r)
            } else {
                renderer.surface(r)
            }
        })
        .transpose()?;
    let input = input_rect
        .map(|r| {
            if headless_leaf {
                headless_input(r)
            } else {
                renderer.input_strip(r)
            }
        })
        .transpose()?;
    let mut source = card.clone();
    // Cached primitives are raw. Every component/ancestor is composed by its
    // tree group, except the explicitly partitioned Recess root handled below.
    if headless_leaf || backdrop.is_some() {
        source.component_alpha = 1.;
    }
    Ok(Card {
        frame_rect,
        image: content::frame(&renderer.raster, card)?,
        source,
        tone: scene.text_tone,
        system_ink: renderer.system_ink,
        subject_backdrop: SubjectBackdrop::planar(card.surface_alpha, scene.text_tone),
        calendar_unverified: scene.public_calendar_unverified,
        render_pending: true,
        painted_hover: None,
        input,
        body,
        page: 0,
        surface,
        backdrop,
        dynamic,
        recess_regions,
        clock_tick: None,
    })
}
fn parent_index(tree: &ScenePaintTree, index: usize) -> Result<Option<usize>> {
    tree.nodes[index]
        .parent
        .map(|key| {
            tree.nodes[..index]
                .iter()
                .position(|n| n.key == key)
                .ok_or_else(invalid)
        })
        .transpose()
}
fn subject_backdrop(tree: &ScenePaintTree, leaf: usize, tone: TextTone) -> Result<SubjectBackdrop> {
    // Two grayscale basis samples suffice because each known layer is white
    // source-over followed by the existing subtree's single local opacity.
    let glass = tree.nodes[leaf].glass.map_or(0., |g| g.surface_alpha);
    let (mut base, mut base_alpha) = (glass, glass);
    let (mut black, mut black_alpha) = (0., 1.);
    let mut current = Some(leaf);
    while let Some(index) = current {
        let node = &tree.nodes[index];
        if index != leaf {
            let glass = node.glass.map_or(0., |g| g.surface_alpha);
            base += glass * (1. - base_alpha);
            base_alpha += glass * (1. - base_alpha);
            black += glass * (1. - black_alpha);
            black_alpha += glass * (1. - black_alpha);
        }
        base *= node.local_opacity;
        base_alpha *= node.local_opacity;
        black *= node.local_opacity;
        black_alpha *= node.local_opacity;
        current = parent_index(tree, index)?;
    }
    let theme = theme_backdrop(tone);
    Ok(SubjectBackdrop {
        base: base + theme * (1. - base_alpha),
        filled_black: black + theme * (1. - black_alpha),
        opacity: tree.nodes[leaf].effective_opacity,
    })
}
fn descendant(tree: &ScenePaintTree, index: usize, ancestor: usize) -> bool {
    let mut p = Some(index);
    while let Some(i) = p {
        if i == ancestor {
            return true;
        }
        p = parent_index(tree, i).ok().flatten();
    }
    false
}
fn drawable(tree: &ScenePaintTree, index: usize) -> bool {
    if Area::clip(tree.nodes[index].clip).empty() {
        return false;
    }
    tree.nodes
        .iter()
        .enumerate()
        .any(|(i, n)| descendant(tree, i, index) && (n.glass.is_some() || n.card_index.is_some()))
}
fn validate(tree: &ScenePaintTree, cards: &[SceneCard]) -> Result<Vec<usize>> {
    if tree.nodes.len() > 128 || cards.len() > 64 {
        return Err(invalid());
    }
    let mut seen = Vec::new();
    let mut card_seen = vec![false; cards.len()];
    let mut roots = Vec::new();
    let mut top_glass = 0;
    for (i, n) in tree.nodes.iter().enumerate() {
        if seen.contains(&n.key)
            || ![n.local_opacity, n.effective_opacity]
                .iter()
                .all(|v| v.is_finite() && (0. ..=1.).contains(v))
        {
            return Err(invalid());
        }
        seen.push(n.key);
        let p = parent_index(tree, i)?;
        let expected = p.map_or(1., |p| tree.nodes[p].effective_opacity) * n.local_opacity;
        if (expected - n.effective_opacity).abs() > 0.0001 {
            return Err(invalid());
        }
        let a = Area::rect(n.rect);
        let clip = Area::clip(n.clip);
        if ![
            n.rect.x,
            n.rect.y,
            n.rect.width,
            n.rect.height,
            n.clip.x,
            n.clip.y,
            n.clip.width,
            n.clip.height,
        ]
        .iter()
        .all(|v| v.is_finite())
            || n.rect.width < 0.
            || n.rect.height < 0.
            || n.clip.width < 0.
            || n.clip.height < 0.
            || ((a.empty() || clip.empty()) && drawable(tree, i))
            || n.rect.width > 8192.
            || n.rect.height > 8192.
            || (!clip.empty() && a.intersection(clip) != clip)
        {
            return Err(invalid());
        }
        if let Some(p) = p {
            if !clip.empty() && Area::clip(tree.nodes[p].clip).intersection(clip) != clip {
                return Err(invalid());
            }
        }
        if let Some(card) = n.card_index {
            if card >= cards.len()
                || card_seen[card]
                || cards[card].rect != n.rect
                || (cards[card].component_alpha - n.local_opacity).abs() > 0.0001
            {
                return Err(invalid());
            }
            let m = n.glass.ok_or_else(invalid)?;
            if (m.surface_alpha - cards[card].surface_alpha).abs() > 0.0001
                || (m.edge_alpha - cards[card].edge_alpha).abs() > 0.0001
                || n.widget_kind.and_then(|k| k.component_kind()) != Some(cards[card].kind)
            {
                return Err(invalid());
            }
            if let Some(identity) = cards[card].content_identity {
                if identity.slot.scope != n.key.scope || identity.slot.node_id != n.key.id {
                    return Err(invalid());
                }
            }
            card_seen[card] = true;
        } else if n.widget_kind.is_some() {
            return Err(invalid());
        }
        let mut ancestor = p;
        let mut glass_depth = usize::from(n.glass.is_some());
        let mut graph_depth = 1;
        while let Some(a) = ancestor {
            graph_depth += 1;
            glass_depth += usize::from(tree.nodes[a].glass.is_some());
            ancestor = parent_index(tree, a)?;
        }
        let implicit = usize::from(n.card_index.is_some_and(|i| {
            matches!(
                cards[i].content,
                CardContent::Courses(_) | CardContent::Homework(_)
            )
        }));
        if graph_depth > 16 || glass_depth + implicit > 2 {
            return Err(invalid());
        }
        if let Some(m) = n.glass {
            if ![m.surface_alpha, m.edge_alpha]
                .iter()
                .all(|v| v.is_finite() && (0. ..=1.).contains(v))
            {
                return Err(invalid());
            }
            if glass_depth == 1 {
                top_glass += 1;
            }
        }
        if n.card_index
            .is_some_and(|c| matches!(cards[c].content, CardContent::Recess { .. }))
        {
            continue;
        }
        if (n.glass.is_some() || n.local_opacity < 1.)
            && drawable(tree, i)
            && !roots.iter().any(|root| descendant(tree, i, *root))
        {
            roots.push(i);
        }
    }
    if card_seen.contains(&false) || top_glass > 8 {
        return Err(invalid());
    }
    if cards
        .iter()
        .map(|c| c.visible_leaf_limit as usize)
        .sum::<usize>()
        > 64
    {
        return Err(invalid());
    }
    Ok(roots)
}
fn group_bounds(tree: &ScenePaintTree, root: usize) -> Result<Rect> {
    let mut area = Area {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    for (i, n) in tree.nodes.iter().enumerate() {
        if descendant(tree, i, root) && (n.glass.is_some() || n.card_index.is_some()) {
            area = area.union(Area::rect(n.rect).intersection(Area::clip(n.clip)));
        }
    }
    if area.empty() {
        return Err(invalid());
    }
    let mut rect = area.logical();
    // Edge clipping can leave fewer than eight pixels visible. Retain a
    // valid transparent backing surface; subtree clipping still limits ink
    // and input to the actual one-pixel visible region.
    rect.width = rect.width.max(8.);
    rect.height = rect.height.max(8.);
    Ok(rect)
}
fn background(g: &Graphics, node: &fc_presentation::scene::ScenePaintNode) -> Result<Surface> {
    let s = headless(node.rect)?;
    let target = g.target(&s.dib)?;
    let m = node.glass.ok_or_else(invalid)?;
    // SAFETY: this own headless DIB and local target remain on this UI thread;
    // only raw container fill/edge are cached, no ancestor opacity is baked in.
    unsafe {
        target.BeginDraw();
        target.Clear(Some(&D2D1_COLOR_F::default()));
        backdrop::draw_material(
            &target,
            node.rect.width,
            node.rect.height,
            m.surface_alpha,
            m.edge_alpha,
        )?;
        target.EndDraw(None, None)?;
    }
    Ok(s)
}
fn blend(dst: &mut [u8], area: Area, src: &[u8], source: Area, clip: Area, opacity: f32) {
    let part = area.intersection(source).intersection(clip);
    if part.empty() {
        return;
    }
    let opacity = (opacity * 255.).round() as u16;
    for y in part.top..part.bottom {
        for x in part.left..part.right {
            let si = ((y - source.top) as usize * source.width() + (x - source.left) as usize) * 4;
            let di = ((y - area.top) as usize * area.width() + (x - area.left) as usize) * 4;
            let alpha = (u16::from(src[si + 3]) * opacity + 127) / 255;
            for k in 0..4 {
                let value = (u16::from(src[si + k]) * opacity + 127) / 255;
                dst[di + k] =
                    (value + (u16::from(dst[di + k]) * (255 - alpha) + 127) / 255).min(255) as u8;
            }
        }
    }
}
fn group_scratch_reserve(tree: &ScenePaintTree, root: usize) -> Result<u64> {
    let patch = Area::rect(group_bounds(tree, root)?);
    let mut active = vec![None; tree.nodes.len()];
    let mut peak = 0;
    for (index, node) in tree.nodes.iter().enumerate() {
        if !descendant(tree, index, root) {
            continue;
        }
        let inherited = if index == root {
            0
        } else {
            let Some(bytes) = parent_index(tree, index)?.and_then(|p| active[p]) else {
                continue;
            };
            bytes
        };
        let clip = patch.intersection(Area::clip(node.clip));
        if node.local_opacity == 0. || clip.empty() {
            continue;
        }
        let live = inherited
            + if node.local_opacity < 1. {
                clip.bytes()?
            } else {
                0
            };
        active[index] = Some(live);
        peak = peak.max(live);
    }
    // compose_group's root patch coexists only with one ancestor chain of
    // temporary opacity groups. Sibling scratch is released before the next.
    Ok(patch.bytes()? + peak)
}
fn contents(
    t: &TreeRenderer,
    index: usize,
    cards: &[Card],
    dst: &mut [u8],
    area: Area,
    budget: &mut Budget,
) -> Result<()> {
    let node = &t.tree.nodes[index];
    let clip = area.intersection(Area::clip(node.clip));
    if clip.empty() {
        return Ok(());
    }
    if let Some(bg) = t.backgrounds[index].as_ref() {
        blend(dst, area, bg.dib.pixels(), Area::rect(bg.rect), clip, 1.);
    }
    if let Some(card) = node.card_index {
        let c = &cards[card];
        for s in std::iter::once(&c.surface)
            .chain(c.dynamic.iter())
            .chain(c.input.iter().map(|i| &i.surface))
        {
            blend(dst, area, s.dib.pixels(), Area::rect(s.rect), clip, 1.);
        }
    }
    for &child in &t.child_nodes[index] {
        paint(t, child, cards, dst, area, budget)?;
    }
    Ok(())
}
fn paint(
    t: &TreeRenderer,
    index: usize,
    cards: &[Card],
    dst: &mut [u8],
    area: Area,
    budget: &mut Budget,
) -> Result<()> {
    let n = &t.tree.nodes[index];
    if n.local_opacity == 0. || area.intersection(Area::clip(n.clip)).empty() {
        return Ok(());
    }
    if n.local_opacity < 1. {
        let clipped = area.intersection(Area::clip(n.clip));
        let bytes = clipped.bytes()?;
        budget.reserve(bytes)?;
        let mut group = vec![0; bytes as usize];
        // Vec<u8> has exact initialized length; charge any allocator-selected
        // capacity before allowing this owner to coexist with prior scratch.
        if group.capacity() > group.len() {
            budget.reserve((group.capacity() - group.len()) as u64)?;
        }
        let charged = group.capacity() as u64;
        contents(t, index, cards, &mut group, clipped, budget)?;
        blend(dst, area, &group, clipped, clipped, n.local_opacity);
        drop(group);
        budget.live -= charged;
    } else {
        contents(t, index, cards, dst, area, budget)?;
    }
    Ok(())
}
fn compose_group(t: &mut TreeRenderer, group: usize, cards: &[Card], patch: Area) -> Result<()> {
    let root = t.groups[group].node;
    let rect = Area::rect(t.groups[group].input.surface.rect);
    let patch = patch.intersection(rect);
    if patch.empty() {
        return Ok(());
    }
    let bytes = patch.bytes()?;
    let mut budget = Budget {
        base: t.base_bytes,
        live: 0,
        peak: 0,
    };
    budget.reserve(bytes)?;
    let mut pixels = vec![0; bytes as usize];
    if pixels.capacity() > pixels.len() {
        budget.reserve((pixels.capacity() - pixels.len()) as u64)?;
    }
    paint(t, root, cards, &mut pixels, patch, &mut budget)?;
    let dst = t.groups[group].input.surface.dib.pixels_mut();
    for y in patch.top..patch.bottom {
        let from = (y - patch.top) as usize * patch.width() * 4;
        let to = ((y - rect.top) as usize * rect.width() + (patch.left - rect.left) as usize) * 4;
        dst[to..to + patch.width() * 4].copy_from_slice(&pixels[from..from + patch.width() * 4]);
    }
    t.scratch_peak = t.scratch_peak.max(budget.peak);
    let relative = RECT {
        left: patch.left - rect.left,
        top: patch.top - rect.top,
        right: patch.right - rect.left,
        bottom: patch.bottom - rect.top,
    };
    t.groups[group].dirty = Some(match t.groups[group].dirty {
        None => relative,
        Some(r) => RECT {
            left: r.left.min(relative.left),
            top: r.top.min(relative.top),
            right: r.right.max(relative.right),
            bottom: r.bottom.max(relative.bottom),
        },
    });
    Ok(())
}
fn aggregate_inputs(t: &mut TreeRenderer, cards: &[Card]) {
    for group in &mut t.groups {
        // Reuse the previous target allocation. Input aggregation runs on every
        // publication tick even when no hit rectangle changed.
        let mut targets = std::mem::take(&mut group.scratch_targets);
        targets.clear();
        let origin = group.input.surface.rect;
        for &i in &group.node_indices {
            let node = &t.tree.nodes[i];
            let Some(card_index) = node.card_index else {
                continue;
            };
            if node.effective_opacity == 0. {
                continue;
            }
            let Some(input) = &cards[card_index].input else {
                continue;
            };
            for hit in input.state.targets.borrow().iter() {
                let rect = Rect {
                    x: input.surface.rect.x + hit.rect.x,
                    y: input.surface.rect.y + hit.rect.y,
                    ..hit.rect
                };
                let rect = Area::rect(rect)
                    .intersection(Area::clip(node.clip))
                    .intersection(Area::rect(origin));
                if rect.empty() {
                    continue;
                }
                let action = match hit.action {
                    InputAction::Page(forward) => InputAction::TreePage {
                        key: node.key,
                        card_index,
                        forward,
                    },
                    _ => hit.action.clone(),
                };
                targets.push(HitTarget {
                    rect: Rect {
                        x: (rect.left - origin.x.round() as i32) as f32,
                        y: (rect.top - origin.y.round() as i32) as f32,
                        width: rect.width() as f32,
                        height: rect.height() as f32,
                    },
                    action,
                });
            }
        }
        let mut current = group.input.state.targets.borrow_mut();
        if *current != targets {
            group.input.state.pressed.set(None);
            group.input.state.hovered.set(None);
            group
                .input
                .state
                .layout_epoch
                .set(group.input.state.layout_epoch.get().saturating_add(1));
            let previous = std::mem::replace(&mut *current, targets);
            group.scratch_targets = previous;
        } else {
            group.scratch_targets = targets;
        }
    }
}
fn context(scene: &SceneSnapshot, g: &PublicationGuard<'_>, probe: bool) -> InputContext {
    InputContext {
        generation: scene.generation,
        source_revision: scene.source_revision,
        captured_at: scene.captured_at,
        valid_until: scene.valid_until,
        gate: g.gate.clone(),
        lease: g.lease,
        probe,
    }
}
fn upload_patch(group: &mut Group, force: bool) -> Result<bool> {
    let Some(dirty) = group.dirty.or_else(|| {
        force.then_some(RECT {
            left: 0,
            top: 0,
            right: group.input.surface.dib.width,
            bottom: group.input.surface.dib.height,
        })
    }) else {
        return Ok(false);
    };
    let s = &group.input.surface;
    let point = POINT {
        x: s.rect.x.round() as i32,
        y: s.rect.y.round() as i32,
    };
    let size = SIZE {
        cx: s.dib.width,
        cy: s.dib.height,
    };
    let src = POINT::default();
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcSrc: s.dib.dc,
        pptDst: &point,
        psize: &size,
        pptSrc: &src,
        pblend: &blend,
        dwFlags: ULW_ALPHA,
        prcDirty: if force { std::ptr::null() } else { &dirty },
        ..Default::default()
    };
    // SAFETY: Vista+ API; every pointer and own selected DIB survives this
    // synchronous call. A fresh publication gate precedes it. Dirty is in this
    // root HWND's client coordinates; it never targets any external window.
    if !unsafe { UpdateLayeredWindowIndirect(s.window.0, &info) }.as_bool() {
        return Err(Error::from_thread());
    }
    group.dirty = None;
    Ok(true)
}

pub(super) fn present(
    renderer: &mut DesktopRenderer,
    scene: &SceneSnapshot,
    now: LocalDateTime,
    guard: &PublicationGuard<'_>,
) -> Result<PresentOutcome> {
    let source = scene.paint_tree.as_ref().ok_or_else(invalid)?;
    let changed = renderer.tree.as_ref().is_none_or(|t| {
        t.tree != *source
            || t.original_cards != scene.cards
            || t.tone != scene.text_tone
            || t.system_ink != renderer.system_ink
            || t.unverified != scene.public_calendar_unverified
            || t.lesson_control != scene.lesson_control
    });
    if changed {
        if renderer.lesson_transition {
            renderer.hide();
            retain_lesson_windows(renderer);
        } else {
            retain_visible_windows(renderer);
            // Existing root windows remain visible as a bridge. New windows
            // must still take the restoring publication path below.
            renderer.hidden = true;
        }
        renderer.tree = None;
        renderer.cards.clear();
        renderer.last_scene = None;
        let roots = validate(source, &scene.cards)?;
        let mut total = 0;
        let mut target_reserve = 0;
        let mut special =
            Vec::with_capacity(scene.cards.len() + usize::from(scene.lesson_control.is_some()));
        let mut backgrounds = (0..source.nodes.len())
            .map(|_| None)
            .collect::<Vec<Option<Surface>>>();
        for (i, n) in source.nodes.iter().enumerate() {
            if n.glass.is_some() && n.card_index.is_none() {
                charge(&mut total, n.rect)?;
                target_reserve = target_reserve.max(surface_bytes(n.rect)?);
                if total + target_reserve > DIB_BUDGET {
                    return Err(oom());
                }
                backgrounds[i] = Some(background(&renderer.graphics, n)?);
            }
        }
        let mut groups = Vec::with_capacity(roots.len());
        for node in roots {
            let rect = group_bounds(source, node)?;
            charge(&mut total, rect)?;
            let mut input = renderer.input_strip(rect)?;
            if let Some(index) = renderer
                .retained_windows
                .iter()
                .position(|old| old.key == source.nodes[node].key && old.rect == rect)
            {
                let old = renderer.retained_windows.swap_remove(index);
                // Replace the pixels of the same layered HWND in one upload;
                // overlapping old/new translucent windows would change opacity.
                input.surface.window = old.window;
                input.state = old.state;
            }
            groups.push(Group {
                node,
                node_indices: source
                    .nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(index, _)| descendant(source, index, node).then_some(index))
                    .collect(),
                input,
                dirty: None,
                scratch_targets: Vec::with_capacity(4),
            });
        }
        for group in &groups {
            target_reserve = target_reserve.max(group_scratch_reserve(source, group.node)?);
        }
        if total + target_reserve > DIB_BUDGET {
            return Err(oom());
        }
        let prepared_control = if let Some(control) = &scene.lesson_control {
            special.push(scene.cards.len());
            let card = SceneCard {
                content_display_ref: None,
                content_identity: None,
                kind: ComponentKind::Schedule,
                rect: control.rect,
                font_dip: 16.,
                component_alpha: 1.,
                surface_alpha: 0.03,
                edge_alpha: 0.5,
                content: CardContent::LessonControl {
                    caption: control.caption.clone(),
                    can_change: control.can_change,
                },
                page: Default::default(),
                visible_leaf_limit: 1,
            };
            let mut c = make_card(renderer, &card, scene, false, false, &mut total, 0)?;
            target_reserve = target_reserve.max(render_reserve(&c)?);
            if total + target_reserve > DIB_BUDGET {
                return Err(oom());
            }
            render_card(&renderer.graphics, &mut c)?;
            renderer.metrics.drawn_frames += 1;
            Some(c)
        } else {
            None
        };
        let order = scene.cards.iter().enumerate();
        for (i, card) in order
            .clone()
            .filter(|(_, c)| !matches!(c.content, CardContent::Recess { .. }))
            .chain(order.filter(|(_, c)| matches!(c.content, CardContent::Recess { .. })))
        {
            let recess = matches!(card.content, CardContent::Recess { .. });
            if recess {
                special.push(i);
            }
            let max_dynamic_bytes = if recess {
                recess_dynamic_budget(&renderer.graphics, card, total, target_reserve)?
            } else {
                0
            };
            let mut c = make_card(
                renderer,
                card,
                scene,
                !recess,
                source.nodes.iter().any(|node| {
                    node.card_index == Some(i) && source.manual_viewports.contains(&node.key)
                }),
                &mut total,
                max_dynamic_bytes,
            )?;
            let leaf = source
                .nodes
                .iter()
                .position(|n| n.card_index == Some(i))
                .ok_or_else(invalid)?;
            c.subject_backdrop = subject_backdrop(source, leaf, scene.text_tone)?;
            target_reserve = target_reserve.max(render_reserve(&c)?);
            if total + target_reserve > DIB_BUDGET {
                return Err(oom());
            }
            render_card(&renderer.graphics, &mut c)?;
            if recess {
                scale_dib(&mut c.surface.dib, card.component_alpha);
            }
            renderer.metrics.drawn_frames += 1;
            renderer.metrics.text_layouts += c.body.blocks.len() as u64;
            renderer.cards.insert(i.min(renderer.cards.len()), c);
        }
        if let Some(control) = prepared_control {
            renderer.cards.push(control);
        }
        special.sort_unstable();
        if total + target_reserve > DIB_BUDGET {
            return Err(oom());
        }
        let mut t = TreeRenderer {
            tree: source.clone(),
            original_cards: scene.cards.clone(),
            tone: scene.text_tone,
            system_ink: renderer.system_ink,
            unverified: scene.public_calendar_unverified,
            card_count: scene.cards.len(),
            card_nodes: {
                let mut nodes = vec![None; scene.cards.len()];
                for (node_index, node) in source.nodes.iter().enumerate() {
                    if let Some(card_index) = node.card_index {
                        if let Some(slot) = nodes.get_mut(card_index) {
                            if slot.is_none() {
                                *slot = Some(node_index);
                            }
                        }
                    }
                }
                nodes
            },
            child_nodes: {
                let mut children = (0..source.nodes.len())
                    .map(|_| Vec::new())
                    .collect::<Vec<_>>();
                for index in 0..source.nodes.len() {
                    if let Some(parent) = parent_index(source, index)? {
                        children[parent].push(index);
                    }
                }
                children
            },
            groups,
            backgrounds,
            special,
            lesson_control: scene.lesson_control.clone(),
            base_bytes: total,
            scratch_peak: target_reserve,
        };
        for i in 0..t.groups.len() {
            let patch = Area::rect(t.groups[i].input.surface.rect);
            compose_group(&mut t, i, &renderer.cards, patch)?;
        }
        aggregate_inputs(&mut t, &renderer.cards);
        renderer.tree = Some(t);
        renderer.last_scene = Some(scene.generation);
        renderer.last_revision = Some(scene.source_revision);
    }
    // Generation and revision changes can revoke input while leaving the
    // composed pixels untouched. Keep the existing group HWNDs in that case.
    renderer.last_scene = Some(scene.generation);
    renderer.last_revision = Some(scene.source_revision);
    let mut t = renderer.tree.take().ok_or_else(invalid)?;
    let result = (|| -> Result<PresentOutcome> {
        for card in renderer.cards.iter_mut().take(t.card_count) {
            let Some(input) = &card.input else { continue };
            let action = t.groups.iter().find_map(|group| {
                let index = group.input.state.hovered.get()?;
                group
                    .input
                    .state
                    .targets
                    .borrow()
                    .get(index)
                    .map(|t| t.action.clone())
            });
            input.state.hovered.set(action.and_then(|action| {
                input
                    .state
                    .targets
                    .borrow()
                    .iter()
                    .position(|t| t.action == action)
            }));
        }
        let mut patches = Vec::with_capacity(t.card_count);
        let mut updated = false;
        for (index, card) in renderer.cards.iter_mut().enumerate() {
            refresh_hover(card);
            let effective = if index < t.card_count {
                t.card_nodes
                    .get(index)
                    .and_then(|node| node.map(|node| t.tree.nodes[node].effective_opacity))
                    .unwrap_or(0.)
            } else {
                card.source.component_alpha
            };
            if effective == 0. {
                continue;
            }
            let mut patch = None;
            if card.render_pending {
                render_card(&renderer.graphics, card)?;
                if matches!(card.source.content, CardContent::Recess { .. }) {
                    scale_dib(
                        &mut card.surface.dib,
                        t.original_cards[index].component_alpha,
                    );
                }
                patch = Some(Area::rect(card.source.rect));
                renderer.metrics.drawn_frames += 1;
                updated = true;
            }
            let tick = match card.source.content {
                CardContent::Clock(v) => Some(if v.show_seconds {
                    now.second_of_day()
                } else {
                    now.second_of_day() / 60
                }),
                CardContent::Recess { .. } => Some(now.second_of_day()),
                _ => None,
            };
            if tick.is_some() && card.clock_tick != tick {
                render_dynamic(&renderer.graphics, card, now)?;
                if matches!(card.source.content, CardContent::Recess { .. }) {
                    if let Some(s) = &mut card.dynamic {
                        scale_dib(&mut s.dib, t.original_cards[index].component_alpha);
                    }
                }
                card.clock_tick = tick;
                renderer.metrics.drawn_frames += 1;
                updated = true;
                if let Some(d) = &card.dynamic {
                    patch = Some(patch.map_or(Area::rect(d.rect), |r| r.union(Area::rect(d.rect))));
                }
            }
            if index < t.card_count {
                if let Some(patch) = patch {
                    patches.push((index, patch));
                }
            }
        }
        for (card, patch) in patches {
            let node = t
                .card_nodes
                .get(card)
                .and_then(|node| *node)
                .ok_or_else(invalid)?;
            for group in 0..t.groups.len() {
                if descendant(&t.tree, node, t.groups[group].node) {
                    compose_group(&mut t, group, &renderer.cards, patch)?;
                }
            }
        }
        aggregate_inputs(&mut t, &renderer.cards);
        for group in &t.groups {
            group
                .input
                .state
                .context
                .replace(Some(context(scene, guard, renderer.hidden_probe)));
        }
        for index in &t.special {
            if let Some(input) = &renderer.cards[*index].input {
                input
                    .state
                    .context
                    .replace(Some(context(scene, guard, renderer.hidden_probe)));
            }
        }
        if renderer.hidden_probe {
            return Ok(PresentOutcome::Offscreen);
        }
        let restoring = renderer.hidden;
        let restoring_inputs = renderer.input_hidden && !restoring;
        for group in &mut t.groups {
            if !publication_allowed(scene, guard)? {
                return Ok(PresentOutcome::Hidden);
            }
            let partial = !restoring && group.dirty.is_some();
            if upload_patch(group, restoring)? {
                renderer.metrics.uploaded_frames += 1;
                if partial {
                    renderer.metrics.partial_uploads += 1;
                }
                if restoring {
                    renderer.metrics.forced_uploads += 1;
                }
            }
        }
        for index in &t.special {
            let card = &mut renderer.cards[*index];
            let alpha = if *index < t.card_count {
                t.original_cards[*index].component_alpha
            } else {
                card.source.component_alpha
            };
            if alpha == 0. {
                continue;
            }
            if card.surface.dirty || restoring {
                if let Some(backdrop) = &card.backdrop {
                    for layer in [&backdrop.fill, &backdrop.edge] {
                        if !publication_allowed(scene, guard)? {
                            return Ok(PresentOutcome::Hidden);
                        }
                        layer.apply()?;
                        renderer.metrics.backdrop_updates += 1;
                    }
                }
                if !publication_allowed(scene, guard)? {
                    return Ok(PresentOutcome::Hidden);
                }
                upload(&card.surface)?;
                card.surface.dirty = false;
                renderer.metrics.uploaded_frames += 1;
            }
            for s in card
                .dynamic
                .iter_mut()
                .chain(card.input.iter_mut().map(|i| &mut i.surface))
            {
                if s.dirty || restoring {
                    if !publication_allowed(scene, guard)? {
                        return Ok(PresentOutcome::Hidden);
                    }
                    upload(s)?;
                    s.dirty = false;
                    renderer.metrics.uploaded_frames += 1;
                }
            }
        }
        if restoring {
            for group in &t.groups {
                if !publication_allowed(scene, guard)? {
                    return Ok(PresentOutcome::Hidden);
                }
                group.input.surface.window.show_resident()?;
            }
            for index in &t.special {
                let card = &renderer.cards[*index];
                let alpha = if *index < t.card_count {
                    t.original_cards[*index].component_alpha
                } else {
                    card.source.component_alpha
                };
                if alpha == 0. {
                    continue;
                }
                let mut windows = Vec::new();
                if let Some(b) = &card.backdrop {
                    windows.push(&b.fill.window);
                    windows.push(&b.edge.window);
                }
                windows.push(&card.surface.window);
                windows.extend(card.dynamic.iter().map(|s| &s.window));
                windows.extend(card.input.iter().map(|i| &i.surface.window));
                for window in windows {
                    if !publication_allowed(scene, guard)? {
                        return Ok(PresentOutcome::Hidden);
                    }
                    window.show_resident()?;
                }
            }
            renderer.hidden = false;
        }
        if restoring_inputs {
            for group in &t.groups {
                if !publication_allowed(scene, guard)? {
                    return Ok(PresentOutcome::Hidden);
                }
                group.input.surface.window.show_resident()?;
            }
            for index in &t.special {
                if let Some(input) = &renderer.cards[*index].input {
                    if !publication_allowed(scene, guard)? {
                        return Ok(PresentOutcome::Hidden);
                    }
                    input.surface.window.show_resident()?;
                }
            }
        }
        renderer.input_hidden = false;
        renderer.repair_layer()?;
        Ok(if changed || updated || restoring {
            PresentOutcome::Published
        } else {
            PresentOutcome::Unchanged
        })
    })();
    renderer.tree = Some(t);
    if result.as_ref().is_ok_and(|o| *o == PresentOutcome::Hidden) || result.is_err() {
        if result.is_err() {
            renderer.end_lesson_transition();
        }
        renderer.hide();
        renderer.clear_retained_windows();
    } else if result.as_ref().is_ok_and(|o| {
        matches!(
            o,
            PresentOutcome::Published | PresentOutcome::Unchanged | PresentOutcome::Offscreen
        )
    }) {
        renderer.clear_retained_windows();
    }
    refresh_metrics(renderer);
    result
}
fn scale_dib(dib: &mut Dib, alpha: f32) {
    let alpha = (alpha * 255.).round() as u16;
    for v in dib.pixels_mut() {
        *v = ((u16::from(*v) * alpha + 127) / 255) as u8;
    }
}

pub(super) fn take_events(renderer: &mut DesktopRenderer) -> Result<Vec<DesktopEvent>> {
    let Some(tree) = &renderer.tree else {
        return Ok(Vec::new());
    };
    let mut actions = Vec::new();
    for group in &tree.groups {
        let turns: Vec<_> = group.input.state.turns.borrow_mut().drain(..).collect();
        if !group
            .input
            .state
            .context
            .borrow()
            .as_ref()
            .is_some_and(input_allowed)
        {
            continue;
        }
        for (generation, action) in turns {
            if renderer.last_scene == Some(generation) {
                actions.push((generation, action));
            }
        }
    }
    let mut output = Vec::new();
    for (generation, action) in actions {
        if let InputAction::TreePage {
            key,
            card_index,
            forward,
        } = action
        {
            let t = renderer.tree.as_ref().ok_or_else(invalid)?;
            if !t.tree.nodes.iter().any(|n| {
                n.key == key && n.card_index == Some(card_index) && n.effective_opacity > 0.
            }) {
                continue;
            }
            route_action(
                &mut renderer.cards[card_index],
                generation,
                InputAction::Page(forward),
                &mut output,
            )?;
        } else if let InputAction::ImagePage { identity, page } = action {
            if renderer
                .cards
                .iter()
                .any(|c| content::valid_page(&c.source, identity, page))
            {
                route_nonpage(
                    generation,
                    InputAction::ImagePage { identity, page },
                    &mut output,
                );
            }
        } else {
            // Non-page metadata carries its original source/version IDs. It is
            // already bound to a fresh real group context and original generation.
            route_nonpage(generation, action, &mut output);
        }
    }
    Ok(output)
}
pub(super) fn probe_input(
    renderer: &DesktopRenderer,
    kind: ComponentKind,
    select: &impl Fn(&InputAction) -> bool,
) -> Option<Result<()>> {
    let tree = renderer.tree.as_ref()?;
    for group in &tree.groups {
        let hit = group
            .input
            .state
            .targets
            .borrow()
            .iter()
            .find(|hit| {
                let translated = match hit.action {
                    InputAction::TreePage { forward, .. } => InputAction::Page(forward),
                    _ => hit.action.clone(),
                };
                let owner = match hit.action {
                    InputAction::TreePage { card_index, .. } => tree
                        .original_cards
                        .get(card_index)
                        .is_some_and(|c| c.kind == kind),
                    _ => kind == ComponentKind::Materials,
                };
                owner && select(&translated)
            })
            .cloned();
        if let Some(hit) = hit {
            return Some(send_probe(&group.input, hit.rect));
        }
    }
    None
}
fn send_probe(input: &InputStrip, rect: Rect) -> Result<()> {
    let x = (rect.x + rect.width / 2.).round() as i32;
    let y = (rect.y + rect.height / 2.).round() as i32;
    if !(0..=i16::MAX as i32).contains(&x) || !(0..=i16::MAX as i32).contains(&y) {
        return Err(invalid());
    }
    let position = LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize);
    // SAFETY: explicit hidden diagnostic messages to this exact owned root HWND;
    // no global input, cursor, foreground or activation operation is performed.
    unsafe {
        let _ = SendMessageW(
            input.surface.window.0,
            WM_LBUTTONDOWN,
            Some(WPARAM(0)),
            Some(position),
        );
        let _ = SendMessageW(
            input.surface.window.0,
            WM_LBUTTONUP,
            Some(WPARAM(0)),
            Some(position),
        );
    }
    Ok(())
}
pub(super) fn refresh_metrics(r: &mut DesktopRenderer) {
    let Some(t) = &r.tree else { return };
    r.metrics.components = r.cards.len();
    r.metrics.tree_groups = t.groups.len();
    r.metrics.scratch_peak_bytes = t.scratch_peak;
    r.metrics.dib_bytes = t.base_bytes + t.scratch_peak;
    r.metrics.visible_leaves = r
        .cards
        .iter()
        .take(t.card_count)
        .enumerate()
        .filter(|(i, _)| {
            t.tree
                .nodes
                .iter()
                .any(|n| n.card_index == Some(*i) && n.effective_opacity > 0.)
        })
        .map(|(_, c)| c.body.visible_leaves[c.page])
        .sum();
    r.metrics.gdi_backdrop_layers = t
        .special
        .iter()
        .filter(|i| r.cards[**i].backdrop.is_some())
        .count()
        * 2;
    r.metrics.backdrop_covered_pixels = t
        .special
        .iter()
        .filter(|i| r.cards[**i].backdrop.is_some())
        .map(|i| {
            let rect = r.cards[*i].source.rect;
            rect.width.ceil() as u64 * rect.height.ceil() as u64
        })
        .sum();
    let special_surfaces = t
        .special
        .iter()
        .map(|i| {
            let c = &r.cards[*i];
            1 + usize::from(c.dynamic.is_some())
                + usize::from(c.input.is_some())
                + usize::from(c.backdrop.is_some()) * 2
        })
        .sum::<usize>();
    r.metrics.surfaces = t.groups.len() + special_surfaces;
    r.metrics.visible_windows = if r.hidden { 0 } else { r.metrics.surfaces };
    r.metrics.input_regions = if r.hidden {
        0
    } else {
        t.groups
            .iter()
            .map(|g| g.input.state.targets.borrow().len())
            .sum::<usize>()
            + t.special
                .iter()
                .filter_map(|i| r.cards[*i].input.as_ref())
                .map(|i| i.state.targets.borrow().len())
                .sum::<usize>()
    };
    r.metrics.pages = r
        .cards
        .iter()
        .map(|c| PageMetrics {
            component: c.source.kind,
            page: c.page,
            pages: c.body.pages.len(),
            utf16_units: c.body.units,
        })
        .collect();
}
fn composite_surface(
    pixels: &mut [u8],
    work: Rect,
    width: usize,
    height: usize,
    surface: &Surface,
) {
    let area = Area {
        left: work.x.round() as i32,
        top: work.y.round() as i32,
        right: work.x.round() as i32 + width as i32,
        bottom: work.y.round() as i32 + height as i32,
    };
    blend(
        pixels,
        area,
        surface.dib.pixels(),
        Area::rect(surface.rect),
        area,
        1.,
    );
}
pub(super) fn composite_groups(
    r: &DesktopRenderer,
    pixels: &mut [u8],
    work: Rect,
    width: usize,
    height: usize,
) -> Result<()> {
    if let Some(t) = &r.tree {
        for g in &t.groups {
            composite_surface(pixels, work, width, height, &g.input.surface);
        }
        for index in &t.special {
            if *index >= t.card_count {
                continue;
            }
            let c = &r.cards[*index];
            if t.original_cards[*index].component_alpha == 0. {
                continue;
            }
            if let Some(b) = &c.backdrop {
                b.fill.composite(pixels, work, width, height)?;
                b.edge.composite(pixels, work, width, height)?;
            }
            for s in std::iter::once(&c.surface).chain(c.dynamic.iter()) {
                composite_surface(pixels, work, width, height, s);
            }
        }
    }
    Ok(())
}
impl DesktopRenderer {
    /// Hidden diagnostic input targets only this renderer's exact current slot.
    pub fn probe_image_page(&self, slot: ContentSlotKey, page: u8) -> Result<()> {
        if !self.hidden_probe {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        let tree = self.tree.as_ref().ok_or_else(invalid)?;
        for group in &tree.groups {
            let rect=group.input.state.targets.borrow().iter().find(|t|matches!(t.action,InputAction::ImagePage{identity,page:p} if identity.slot==slot&&p==page)).map(|t|t.rect);
            if let Some(rect) = rect {
                return send_probe(&group.input, rect);
            }
        }
        Err(invalid())
    }
    pub fn probe_next_page_node(&self, key: SceneNodeKey, forward: bool) -> Result<()> {
        if !self.hidden_probe {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        let tree = self.tree.as_ref().ok_or_else(invalid)?;
        for g in &tree.groups {
            let rect=g.input.state.targets.borrow().iter().find(|t|matches!(t.action,InputAction::TreePage{key:k,forward:f,..} if k==key&&f==forward)).map(|t|t.rect);
            if let Some(rect) = rect {
                return send_probe(&g.input, rect);
            }
        }
        Err(invalid())
    }
    pub fn export_preview_bgra(
        &self,
        work: Rect,
        max_width: u16,
        max_height: u16,
    ) -> Result<DesktopPreview> {
        if !self.hidden_probe
            || max_width == 0
            || max_height == 0
            || max_width > 960
            || max_height > 540
            || surface_bytes(work).is_err()
        {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        let scale = (max_width as f32 / work.width)
            .min(max_height as f32 / work.height)
            .min(1.);
        let width = (work.width * scale).floor().max(1.) as u16;
        let height = (work.height * scale).floor().max(1.) as u16;
        let bytes = width as usize * height as usize * 4;
        let base = self
            .tree
            .as_ref()
            .map_or(self.metrics.dib_bytes, |t| t.base_bytes);
        if bytes > 2 * 1024 * 1024 || base + bytes as u64 > DIB_BUDGET {
            return Err(oom());
        }
        let mut pixels = vec![0; bytes];
        if pixels.capacity() > 2 * 1024 * 1024 || base + pixels.capacity() as u64 > DIB_BUDGET {
            return Err(oom());
        }
        let sx = width as f32 / work.width;
        let sy = height as f32 / work.height;
        let mut surfaces = Vec::new();
        if let Some(t) = &self.tree {
            surfaces.extend(t.groups.iter().map(|g| &g.input.surface));
            for index in &t.special {
                let c = &self.cards[*index];
                let alpha = if *index < t.card_count {
                    t.original_cards[*index].component_alpha
                } else {
                    c.source.component_alpha
                };
                if alpha == 0. {
                    continue;
                }
                if let Some(b) = &c.backdrop {
                    b.fill
                        .composite_scaled(&mut pixels, work, width as usize, height as usize)?;
                    b.edge
                        .composite_scaled(&mut pixels, work, width as usize, height as usize)?;
                }
                surfaces.push(&c.surface);
                surfaces.extend(c.dynamic.iter());
                surfaces.extend(c.input.iter().map(|i| &i.surface));
            }
        } else {
            for c in &self.cards {
                if c.source.component_alpha == 0. {
                    continue;
                }
                if let Some(b) = &c.backdrop {
                    b.fill
                        .composite_scaled(&mut pixels, work, width as usize, height as usize)?;
                    b.edge
                        .composite_scaled(&mut pixels, work, width as usize, height as usize)?;
                }
                surfaces.push(&c.surface);
                surfaces.extend(c.dynamic.iter());
                surfaces.extend(c.input.iter().map(|i| &i.surface));
            }
        }
        for surface in surfaces {
            let source = surface.dib.pixels();
            let a = Area::rect(surface.rect);
            for y in 0..height as usize {
                let wy = work.y + (y as f32 + 0.5) / sy;
                let iy = wy.floor() as i32 - a.top;
                if iy < 0 || iy >= surface.dib.height {
                    continue;
                }
                for x in 0..width as usize {
                    let wx = work.x + (x as f32 + 0.5) / sx;
                    let ix = wx.floor() as i32 - a.left;
                    if ix < 0 || ix >= surface.dib.width {
                        continue;
                    }
                    let si = (iy as usize * surface.dib.width as usize + ix as usize) * 4;
                    let di = (y * width as usize + x) * 4;
                    let alpha = source[si + 3] as u16;
                    for k in 0..4 {
                        pixels[di + k] = (source[si + k] as u16
                            + (pixels[di + k] as u16 * (255 - alpha) + 127) / 255)
                            .min(255) as u8;
                    }
                }
            }
        }
        Ok(DesktopPreview {
            width,
            height,
            bgra: pixels,
            source_work: work,
            scale_x: sx,
            scale_y: sy,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fc_domain::{ids::*, layout::LayoutScope};
    use fc_presentation::scene::{ClockContent, PaintGlass, ScenePaintNode};
    use fc_runtime::authority::{AuthorityPublisher, AuthorityStore};
    fn key(n: u64) -> SceneNodeKey {
        SceneNodeKey {
            scope: LayoutScope::Public,
            id: LayoutNodeId::new(n).unwrap(),
        }
    }
    pub(super) fn now() -> LocalDateTime {
        LocalDateTime::new(crate::native::local_now().unwrap().date, 0).unwrap()
    }
    pub(super) fn authority() -> (AuthorityPublisher<()>, HealthGate) {
        let (mut p, a) = AuthorityStore::new((), Revision::new(5), AuthEpoch::new(1));
        p.initialize().unwrap();
        (p, a.gate())
    }
    pub(super) fn guard(gate: &HealthGate, generation: SceneGeneration) -> PublicationGuard<'_> {
        PublicationGuard {
            gate,
            lease: gate
                .lease_for_authorized_scope(
                    DESKTOP_SCOPE,
                    std::time::Instant::now() + std::time::Duration::from_secs(300),
                )
                .unwrap(),
            current_generation: generation,
            settings_open: false,
        }
    }
    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }
    pub(super) fn sample() -> SceneSnapshot {
        let outer = rect(0., 0., 240., 220.);
        let inner = rect(20., 20., 180., 140.);
        SceneSnapshot {
            generation: SceneGeneration::new(1),
            source_revision: Revision::new(5),
            captured_at: now(),
            valid_until: None,
            cards: vec![SceneCard {
                content_display_ref: None,
                content_identity: None,
                kind: ComponentKind::Materials,
                rect: inner,
                font_dip: 18.,
                component_alpha: 1.,
                surface_alpha: 1.,
                edge_alpha: 0.,
                content: CardContent::Text("合成子卡".into()),
                page: Default::default(),
                visible_leaf_limit: 1,
            }],
            paint_tree: Some(ScenePaintTree {
                manual_viewports: vec![],
                public_layout_revision: Revision::new(1),
                subject_profile: None,
                selection_reason: fc_domain::profile::ProfileSelectionReason::Public,
                nodes: vec![
                    ScenePaintNode {
                        key: key(1),
                        parent: None,
                        rect: outer,
                        clip: outer,
                        local_opacity: 1.,
                        effective_opacity: 1.,
                        glass: None,
                        card_index: None,
                        widget_kind: None,
                    },
                    ScenePaintNode {
                        key: key(2),
                        parent: Some(key(1)),
                        rect: outer,
                        clip: outer,
                        local_opacity: 0.5,
                        effective_opacity: 0.5,
                        glass: Some(PaintGlass {
                            surface_alpha: 1.,
                            edge_alpha: 0.,
                        }),
                        card_index: None,
                        widget_kind: None,
                    },
                    ScenePaintNode {
                        key: key(3),
                        parent: Some(key(2)),
                        rect: inner,
                        clip: inner,
                        local_opacity: 1.,
                        effective_opacity: 0.5,
                        glass: Some(PaintGlass {
                            surface_alpha: 1.,
                            edge_alpha: 0.,
                        }),
                        card_index: Some(0),
                        widget_kind: Some(fc_domain::layout::WidgetKind::Materials),
                    },
                ],
            }),
            text_tone: TextTone::Light,
            clock_rollback: false,
            public_calendar_unverified: false,
            lesson_control: None,
        }
    }
    #[test]
    fn generation_only_refresh_reuses_tree_group_surfaces() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = authority();
        let mut scene = sample();
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Offscreen
        );
        let handles: Vec<_> = renderer
            .tree
            .as_ref()
            .unwrap()
            .groups
            .iter()
            .map(|group| group.input.surface.window.0)
            .collect();
        let drawn = renderer.last_metrics().drawn_frames;

        scene.generation = SceneGeneration::new(2);
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Offscreen
        );
        assert_eq!(
            renderer
                .tree
                .as_ref()
                .unwrap()
                .groups
                .iter()
                .map(|group| group.input.surface.window.0)
                .collect::<Vec<_>>(),
            handles
        );
        assert_eq!(renderer.last_metrics().drawn_frames, drawn);
    }

    #[test]
    fn tree_input_layers_restore_after_pixel_preserving_revoke() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = authority();
        let scene = sample();
        let mut renderer = DesktopRenderer::new().unwrap();
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Published
        );
        let input_regions = renderer.last_metrics().input_regions;
        let uploaded = renderer.last_metrics().uploaded_frames;
        assert!(input_regions > 0);

        renderer.revoke_input_keep_pixels();
        assert_eq!(renderer.last_metrics().input_regions, 0);
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Unchanged
        );
        assert_eq!(renderer.last_metrics().input_regions, input_regions);
        assert_eq!(renderer.last_metrics().uploaded_frames, uploaded);
    }

    #[test]
    fn lesson_transition_keeps_only_fixed_public_windows_and_revokes_old_input() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = authority();
        let mut scene = sample();
        let mut clock = scene.cards[0].clone();
        clock.kind = ComponentKind::Clock;
        clock.rect.x += 260.;
        scene.cards.push(clock);
        let tree = scene.paint_tree.as_mut().unwrap();
        let mut nodes = tree.nodes.clone();
        for node in &mut nodes {
            node.key = key(node.key.id.get() + 3);
            node.parent = node.parent.map(|parent| key(parent.id.get() + 3));
            node.rect.x += 260.;
            node.clip.x += 260.;
            if node.card_index.is_some() {
                node.card_index = Some(1);
                node.widget_kind = Some(fc_domain::layout::WidgetKind::Clock);
            }
        }
        tree.nodes.extend(nodes);
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Offscreen
        );
        let previous = scene.generation;
        let handles: Vec<_> = renderer
            .tree
            .as_ref()
            .unwrap()
            .groups
            .iter()
            .map(|g| g.input.surface.window.0)
            .collect();
        scene.generation = SceneGeneration::new(2);
        renderer.renew_input_generation(previous, scene.generation);
        assert!(renderer.tree.as_ref().unwrap().groups.iter().all(|g| g
            .input
            .state
            .context
            .borrow()
            .is_none()));
        renderer
            .present(&scene, now(), &guard(&gate, scene.generation))
            .unwrap();
        assert_eq!(
            handles,
            renderer
                .tree
                .as_ref()
                .unwrap()
                .groups
                .iter()
                .map(|g| g.input.surface.window.0)
                .collect::<Vec<_>>()
        );
        let (material, clock) = {
            let tree = renderer.tree.as_ref().unwrap();
            assert_eq!(tree.groups.len(), 2);
            for group in &tree.groups {
                assert!(group.input.state.context.borrow().is_some());
                // No pixels are uploaded: make the fixture HWND visible solely
                // to inspect retention without displaying test content.
                unsafe {
                    let _ = ShowWindow(group.input.surface.window.0, SW_SHOWNOACTIVATE);
                }
            }
            (
                tree.groups[0].input.surface.window.0,
                tree.groups[1].input.surface.window.0,
            )
        };
        renderer.begin_lesson_transition();
        assert!(!unsafe { IsWindowVisible(material) }.as_bool());
        assert!(unsafe { IsWindowVisible(clock) }.as_bool());
        for group in &renderer.tree.as_ref().unwrap().groups {
            assert!(group.input.state.context.borrow().is_none());
            assert!(group.input.state.turns.borrow().is_empty());
        }
        renderer.release_surfaces();
        assert_eq!(renderer.retained_windows.len(), 1);
        assert!(unsafe { IsWindowVisible(clock) }.as_bool());
        assert!(renderer.cards.is_empty());
        scene.generation = SceneGeneration::new(3);
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Offscreen
        );
        assert!(renderer.retained_windows.is_empty());
        assert!(unsafe { IsWindow(Some(clock)) }.as_bool());
        assert_eq!(
            renderer.tree.as_ref().unwrap().groups[1]
                .input
                .surface
                .window
                .0,
            clock
        );
        assert!(renderer.lesson_transition);
        renderer.end_lesson_transition();
        for group in &renderer.tree.as_ref().unwrap().groups {
            unsafe {
                let _ = ShowWindow(group.input.surface.window.0, SW_SHOWNOACTIVATE);
            }
        }
        let mut stale = guard(&gate, scene.generation);
        stale.current_generation = SceneGeneration::new(1);
        assert_eq!(
            renderer.present(&scene, now(), &stale).unwrap(),
            PresentOutcome::Hidden
        );
        for group in &renderer.tree.as_ref().unwrap().groups {
            assert!(!unsafe { IsWindowVisible(group.input.surface.window.0) }.as_bool());
            assert!(group.input.state.context.borrow().is_none());
        }
    }
    #[test]
    fn material_hover_highlights_only_the_row_and_single_click_opens_once() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = authority();
        let mut scene = sample();
        scene.cards =
            vec![
                super::super::tests::material_scene(crate::native::local_now().unwrap())
                    .cards
                    .into_iter()
                    .find(|card| card.kind == ComponentKind::Materials)
                    .unwrap(),
            ];
        scene.captured_at = crate::native::local_now().unwrap();
        let area = rect(20., 20., 520., 900.);
        scene.cards[0].rect = area;
        for node in &mut scene.paint_tree.as_mut().unwrap().nodes {
            node.rect = area;
            node.clip = area;
            if node.card_index.is_some() {
                node.local_opacity = scene.cards[0].component_alpha;
                node.effective_opacity = 0.5 * node.local_opacity;
                node.glass = Some(PaintGlass {
                    surface_alpha: scene.cards[0].surface_alpha,
                    edge_alpha: scene.cards[0].edge_alpha,
                });
            }
        }
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        renderer
            .present(&scene, scene.captured_at, &guard(&gate, scene.generation))
            .unwrap();
        let group = &renderer.tree.as_ref().unwrap().groups[0];
        let index = group
            .input
            .state
            .targets
            .borrow()
            .iter()
            .position(|t| matches!(t.action, InputAction::MaterialOpen { .. }))
            .unwrap();
        let hit = group.input.state.targets.borrow()[index].rect;
        let hwnd = group.input.surface.window.0;
        let before = renderer.cards[0]
            .input
            .as_ref()
            .unwrap()
            .surface
            .dib
            .pixels()
            .to_vec();
        let local_hit = renderer.cards[0]
            .input
            .as_ref()
            .unwrap()
            .state
            .targets
            .borrow()[index]
            .rect;
        let lp = LPARAM(
            (((hit.y + hit.height / 2.) as i32) << 16 | (hit.x + hit.width / 2.) as i32) as isize,
        );
        unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(lp));
        }
        renderer
            .present(&scene, scene.captured_at, &guard(&gate, scene.generation))
            .unwrap();
        assert!(renderer.take_events().unwrap().is_empty());
        let after = renderer.cards[0]
            .input
            .as_ref()
            .unwrap()
            .surface
            .dib
            .pixels();
        let stride = renderer.cards[0].input.as_ref().unwrap().surface.dib.width as usize;
        let mut changed = 0;
        for (i, (a, b)) in before
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.as_chunks::<4>().0)
            .enumerate()
        {
            if a != b {
                let (x, y) = ((i % stride) as f32, (i / stride) as f32);
                // Fractional DirectWrite row bounds can cover part of the first
                // pixel; test pixel coverage, not its integer top-left point.
                assert!(
                    x >= local_hit.x.floor()
                        && x < (local_hit.x + local_hit.width).ceil()
                        && y >= local_hit.y.floor()
                        && y < (local_hit.y + local_hit.height).ceil(),
                    "changed pixel {x},{y} outside {local_hit:?}"
                );
                changed += 1;
            }
        }
        assert!(
            changed > 100,
            "hover must paint a visible row outline and fill"
        );
        let group = &renderer.tree.as_ref().unwrap().groups[0];
        send_probe(&group.input, hit).unwrap();
        assert!(matches!(
            renderer.take_events().unwrap().as_slice(),
            [DesktopEvent::MaterialOpen { .. }]
        ));
        unsafe {
            SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
        }
        renderer
            .present(&scene, scene.captured_at, &guard(&gate, scene.generation))
            .unwrap();
        assert_eq!(
            renderer.cards[0]
                .input
                .as_ref()
                .unwrap()
                .surface
                .dib
                .pixels(),
            before
        );
    }
    #[test]
    fn manual_card_keeps_all_four_edges_inside_the_visible_frame() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let renderer = DesktopRenderer::new_hidden().unwrap();
        let scene = sample();
        let mut corner = None;
        for (width, height) in [(80., 64.), (280., 84.), (467., 630.)] {
            let mut source = scene.cards[0].clone();
            source.rect = rect(31., 47., width, height);
            source.surface_alpha = 0.;
            source.edge_alpha = 1.;
            let mut total = 0;
            let mut card =
                make_card(&renderer, &source, &scene, true, true, &mut total, 0).unwrap();
            render_card(&renderer.graphics, &mut card).unwrap();
            assert_eq!(card.frame_rect, source.rect);
            let stride = card.surface.rect.width.ceil() as usize;
            let alpha = |x: usize, y: usize| card.surface.dib.pixels()[(y * stride + x) * 4 + 3];
            let w = width as usize;
            let h = height as usize;
            // GDI round regions exclude their right/bottom bounds. Check the
            // complete edge band instead of assuming a symmetric pixel origin.
            let strokes = [
                (0..8).filter(|&y| alpha(w / 2, y) > 0).count(),
                (h - 8..h).filter(|&y| alpha(w / 2, y) > 0).count(),
                (0..8).filter(|&x| alpha(x, h / 2) > 0).count(),
                (w - 8..w).filter(|&x| alpha(x, h / 2) > 0).count(),
            ];
            assert_eq!(strokes, [2; 4], "frame edges at {width}x{height}");
            assert_eq!(alpha(0, 0), 0);
            let rim: Vec<_> = (0..24)
                .flat_map(|y| (0..24).map(move |x| (x, y)))
                .filter(|(x, y)| *x < 8 || *y < 8)
                .map(|(x, y)| alpha(x, y))
                .collect();
            if let Some(previous) = &corner {
                assert_eq!(previous, &rim);
            } else {
                corner = Some(rim);
            }
            // The fixed two-pixel rim never expands with the padded text source.
            assert_eq!(alpha(w - 5, h / 2), 0);
        }
    }
    #[test]
    fn empty_transparent_model_group_remains_selectable_metadata_without_a_surface() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let mut s = sample();
        s.paint_tree.as_mut().unwrap().nodes.push(ScenePaintNode {
            key: key(4),
            parent: Some(key(1)),
            rect: rect(0., 0., 0., 0.),
            clip: rect(0., 0., 0., 0.),
            local_opacity: 0.5,
            effective_opacity: 0.5,
            glass: None,
            card_index: None,
            widget_kind: None,
        });
        let mut r = DesktopRenderer::new_hidden().unwrap();
        r.present(&s, now(), &guard(&gate, s.generation)).unwrap();
        let t = r.tree.as_ref().unwrap();
        assert_eq!(t.groups.len(), 1);
        assert!(t.tree.nodes.iter().any(|n| n.key == key(4)));
        r.release_surfaces();
        assert_eq!(r.metrics.dib_bytes, 0);
        assert_eq!(r.metrics.input_regions, 0);
        assert!(r.tree.is_none());
        assert!(r.cards.is_empty());
    }
    #[test]
    fn resident_and_preview_renderers_share_class_registration_until_last_owner() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let s = sample();
        let resident = DesktopRenderer::new_hidden().unwrap();
        let mut preview = DesktopRenderer::new_hidden().unwrap();
        assert_eq!(*CLASS_OWNERS.lock().unwrap(), 2);
        preview
            .present(&s, now(), &guard(&gate, s.generation))
            .unwrap();
        drop(resident);
        assert_eq!(*CLASS_OWNERS.lock().unwrap(), 1);
        preview
            .present(&s, now(), &guard(&gate, s.generation))
            .unwrap();
        drop(preview);
        assert_eq!(*CLASS_OWNERS.lock().unwrap(), 0);
    }
    #[test]
    fn true_subtree_group_has_single_alpha_in_overlap_and_no_leaf_hwnds() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let s = sample();
        let mut r = DesktopRenderer::new_hidden().unwrap();
        assert_eq!(
            r.present(&s, now(), &guard(&gate, s.generation)).unwrap(),
            PresentOutcome::Offscreen
        );
        let t = r.tree.as_ref().unwrap();
        assert_eq!(t.groups.len(), 1);
        assert!(r.cards.iter().all(|c| c.surface.window.0.is_invalid()));
        let dib = &t.groups[0].input.surface.dib;
        let at = |x: usize, y: usize| dib.pixels()[(y * dib.width as usize + x) * 4 + 3];
        assert_eq!(at(100, 100), 128);
        assert_eq!(at(100, 190), 128);
        // Independently attenuated overlapping opaque parent/child would be 192.
        assert_ne!(at(100, 100), 192);
        assert!(r.metrics.dib_bytes <= DIB_BUDGET);
        assert_eq!(r.metrics.visible_windows, 0);
        let image = r
            .export_preview_bgra(rect(0., 0., 1920., 1080.), 960, 540)
            .unwrap();
        assert_eq!((image.width, image.height), (960, 540));
        assert_eq!(image.bgra.len(), 960 * 540 * 4);
        assert_eq!(image.scale_x, 0.5);
        assert!(r
            .export_preview_bgra(rect(0., 0., 1920., 1080.), 961, 540)
            .is_err());
    }
    #[test]
    fn subject_fill_foreground_follows_known_layers_without_changing_alpha_or_theme_mode() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let foreground = unsafe { GetForegroundWindow() };
        let (_publisher, gate) = authority();
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        let mut scene = sample();
        scene.cards[0].kind = ComponentKind::Homework;
        scene.cards[0].surface_alpha = 0.;
        scene.cards[0].content =
            CardContent::Homework(vec![fc_presentation::scene::HomeworkEntry {
                display_ref: fc_domain::content::ContentDisplayRef {
                    key: fc_domain::content::ContentKey::Homework(
                        fc_domain::content::HomeworkKey {
                            class_id: ClassId::new(1).unwrap(),
                            actual_date: now().date,
                            subject_id: SubjectId::new(1).unwrap(),
                            owner_teacher_id: PrincipalId::new(1).unwrap(),
                        },
                    ),
                    revision: Revision::new(1),
                },
                subject_id: SubjectId::new(1).unwrap(),
                teacher_id: PrincipalId::new(1).unwrap(),
                subject_name: "MMMM".into(),
                teacher_name: "T".into(),
                text: "MMMM".into(),
                color: Rgb {
                    red: 201,
                    green: 164,
                    blue: 164,
                },
                fill_alpha: 1.,
            }]);
        {
            let tree = scene.paint_tree.as_mut().unwrap();
            tree.nodes[1].local_opacity = 1.;
            tree.nodes[1].effective_opacity = 1.;
            // Homework's subject capsule is already the second allowed glass
            // layer; retain the parent opacity group without another glass.
            tree.nodes[1].glass = None;
            tree.nodes[2].effective_opacity = 1.;
            tree.nodes[2].glass.as_mut().unwrap().surface_alpha = 0.;
            tree.nodes[2].widget_kind = Some(fc_domain::layout::WidgetKind::Homework);
        }
        let mut generation = 0;
        let mut draw = |tone, fill, stroke, leaf_glass, parent_opacity, leaf_opacity| {
            generation += 1;
            scene.generation = SceneGeneration::new(generation);
            scene.text_tone = tone;
            scene.cards[0].component_alpha = leaf_opacity;
            scene.cards[0].surface_alpha = leaf_glass;
            let tree = scene.paint_tree.as_mut().unwrap();
            tree.nodes[1].local_opacity = parent_opacity;
            tree.nodes[1].effective_opacity = parent_opacity;
            tree.nodes[2].glass.as_mut().unwrap().surface_alpha = leaf_glass;
            tree.nodes[2].local_opacity = leaf_opacity;
            tree.nodes[2].effective_opacity = parent_opacity * leaf_opacity;
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap();
            let card = &mut renderer.cards[0];
            let header = card
                .body
                .blocks
                .iter()
                .position(|b| b.fill.is_some())
                .unwrap();
            card.body.blocks[header].fill = Some((
                Rgb {
                    red: 201,
                    green: 164,
                    blue: 164,
                },
                fill,
                stroke,
            ));
            render_card(&renderer.graphics, card).unwrap();
            // Read only our completed native DWrite/D2D top-down DIB. Count
            // solid glyph interiors, excluding the surrounding pastel fill.
            let glyphs = |block: &Block| {
                let dib = &card.surface.dib;
                let top =
                    (card.body.top_inset + block.top + CARD_BODY_TEXT_PADDING).ceil() as usize;
                let bottom = ((card.body.top_inset + block.top + block.height).floor() as usize)
                    .min(dib.height as usize);
                let mut dark = 0;
                let mut light = 0;
                for y in top..bottom {
                    for x in CARD_BODY_TEXT_INSET.ceil() as usize..dib.width as usize - 24 {
                        let p = &dib.pixels()[(y * dib.width as usize + x) * 4..][..4];
                        if p[3] >= 220 {
                            dark += usize::from(p[..3].iter().all(|v| *v <= 24));
                            light += usize::from(p[..3].iter().all(|v| *v >= 232));
                        }
                    }
                }
                (dark, light)
            };
            let header_glyphs = glyphs(&card.body.blocks[header]);
            let body = card
                .body
                .blocks
                .iter()
                .skip(header + 1)
                .find(|b| b.fill.is_none())
                .unwrap();
            let body_glyphs = glyphs(body);
            assert_eq!(card.source.component_alpha, 1.);
            assert_eq!(card.tone, tone);
            let mut tree = renderer.tree.take().unwrap();
            let area = Area::rect(tree.groups[0].input.surface.rect);
            compose_group(&mut tree, 0, &renderer.cards, area).unwrap();
            let dib = &tree.groups[0].input.surface.dib;
            let center = (100 * dib.width as usize + 100) * 4;
            let alpha = dib.pixels()[center + 3];
            renderer.tree = Some(tree);
            assert_eq!(renderer.metrics.visible_windows, 0);
            (header_glyphs, body_glyphs, alpha)
        };
        let (pastel, body, _) = draw(TextTone::Light, 1., 0., 0., 1., 1.);
        assert!(pastel.0 > 8 && body.1 > 8);
        let (thin, _, _) = draw(TextTone::Light, 0.01, 0., 0., 1., 1.);
        assert!(thin.1 > 8 && thin.0 == 0);
        let (over_white, _, _) = draw(TextTone::Light, 0.01, 0., 1., 1., 1.);
        // The white background also satisfies the light-pixel predicate;
        // solid dark interiors prove that the glyph itself uses black ink.
        assert!(over_white.0 > 8, "opaque white: {over_white:?}");
        let (attenuated_white, _, alpha) = draw(TextTone::Light, 0.01, 0., 1., 0.5, 0.5);
        assert!(attenuated_white.0 > 8, "faded white: {attenuated_white:?}");
        assert_eq!(alpha, 64); // Leaf and parent each apply their own 0.5 once.
        let (dark_theme, dark_body, _) = draw(TextTone::Dark, 0.01, 0., 0., 1., 1.);
        assert!(dark_theme.0 > 8 && dark_body.0 > 8);
        let (transparent, _, _) = draw(TextTone::Light, 0., 0., 0., 1., 1.);
        assert!(transparent.1 > 8 && transparent.0 == 0);
        let (outline, _, _) = draw(TextTone::Light, 1., 1.5, 0., 1., 1.);
        assert!(outline.1 > 8 && outline.0 == 0);
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }
    #[test]
    fn native_tree_page_is_bound_to_exact_node_when_component_kind_repeats() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let mut s = sample();
        let first = rect(20., 20., 180., 120.);
        let second = rect(20., 160., 180., 120.);
        let outer = rect(0., 0., 240., 320.);
        s.cards[0].rect = first;
        s.cards[0].content = CardContent::Text("完整不可截断的合成资料正文\n".repeat(30));
        let mut c = s.cards[0].clone();
        c.rect = second;
        s.cards.push(c);
        let t = s.paint_tree.as_mut().unwrap();
        t.nodes[0].rect = outer;
        t.nodes[0].clip = outer;
        t.nodes[1].rect = outer;
        t.nodes[1].clip = outer;
        t.nodes[2].rect = first;
        t.nodes[2].clip = first;
        let mut n = t.nodes[2].clone();
        n.key = key(4);
        n.rect = second;
        n.clip = second;
        n.card_index = Some(1);
        t.nodes.push(n);
        let mut r = DesktopRenderer::new_hidden().unwrap();
        r.present(&s, now(), &guard(&gate, s.generation)).unwrap();
        assert!(r.cards.iter().all(|c| c.body.pages.len() > 1));
        r.probe_next_page_node(key(4), true).unwrap();
        assert!(r.take_events().unwrap().is_empty());
        assert_eq!(r.cards[0].page, 0);
        assert_eq!(r.cards[1].page, 1);
        r.present(&s, now(), &guard(&gate, s.generation)).unwrap();
        r.probe_next_page_node(key(4), true).unwrap();
        s.generation = SceneGeneration::new(2);
        r.present(&s, now(), &guard(&gate, s.generation)).unwrap();
        assert!(r.take_events().unwrap().is_empty());
        assert_eq!(r.cards[1].page, 0);
        gate.fault();
        assert!(r.probe_next_page_node(key(4), true).is_ok());
        assert!(r.take_events().unwrap().is_empty());
    }
    #[test]
    fn native_clock_tick_changes_only_owned_patch_without_remeasuring_tree() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let mut s = sample();
        s.cards[0].kind = ComponentKind::Clock;
        s.cards[0].content = CardContent::Clock(ClockContent {
            mode: ClockMode::Digital24,
            show_seconds: true,
        });
        s.paint_tree.as_mut().unwrap().nodes[2].widget_kind =
            Some(fc_domain::layout::WidgetKind::Clock);
        let mut r = DesktopRenderer::new_hidden().unwrap();
        r.present(&s, now(), &guard(&gate, s.generation)).unwrap();
        let before = r.tree.as_ref().unwrap().groups[0]
            .input
            .surface
            .dib
            .pixels()
            .to_vec();
        let layouts = r.metrics.text_layouts;
        r.tree.as_mut().unwrap().groups[0].dirty = None;
        let later = LocalDateTime::new(now().date, 1).unwrap();
        r.present(&s, later, &guard(&gate, s.generation)).unwrap();
        let group = &r.tree.as_ref().unwrap().groups[0];
        let dirty = group.dirty.unwrap();
        let dynamic = Area::rect(r.cards[0].dynamic.as_ref().unwrap().rect);
        assert_eq!(
            dirty,
            RECT {
                left: dynamic.left,
                top: dynamic.top,
                right: dynamic.right,
                bottom: dynamic.bottom
            }
        );
        let after = group.input.surface.dib.pixels();
        let w = group.input.surface.dib.width as usize;
        for y in 0..group.input.surface.dib.height as usize {
            for x in 0..w {
                if x < dynamic.left as usize
                    || x >= dynamic.right as usize
                    || y < dynamic.top as usize
                    || y >= dynamic.bottom as usize
                {
                    let i = (y * w + x) * 4;
                    assert_eq!(&before[i..i + 4], &after[i..i + 4]);
                }
            }
        }
        assert_eq!(layouts, r.metrics.text_layouts);
        assert_eq!(r.metrics.visible_windows, 0);
    }
    #[test]
    fn combined_root_cache_and_simultaneous_scratch_are_rejected_at_original_budget() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        let mut s = sample();
        let large = rect(0., 0., 1600., 1000.);
        for n in s.paint_tree.as_mut().unwrap().nodes.iter_mut().take(2) {
            n.rect = large;
            n.clip = large;
        }
        let mut r = DesktopRenderer::new_hidden().unwrap();
        let result = r.present(&s, now(), &guard(&gate, s.generation));
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code(), E_OUTOFMEMORY);
        assert_eq!(r.metrics.visible_windows, 0);
        assert!(r.tree.is_none());
    }
    #[test]
    fn published_content_sampling_tracks_real_pages_clipping_and_zero_alpha_without_offscreen_visibility(
    ) {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = authority();
        let mut scene = sample();
        scene.cards[0].kind = ComponentKind::Homework;
        scene.cards[0].rect = rect(20., 20., 180., 600.);
        scene.cards[0].content = CardContent::Homework(
            (1..=4)
                .map(|i| fc_presentation::scene::HomeworkEntry {
                    display_ref: ContentDisplayRef {
                        key: fc_domain::content::ContentKey::Homework(
                            fc_domain::content::HomeworkKey {
                                class_id: fc_domain::ids::ClassId::new(1).unwrap(),
                                actual_date: now().date,
                                subject_id: SubjectId::new(i).unwrap(),
                                owner_teacher_id: PrincipalId::new(i).unwrap(),
                            },
                        ),
                        revision: Revision::new(i),
                    },
                    subject_id: SubjectId::new(i).unwrap(),
                    teacher_id: PrincipalId::new(i).unwrap(),
                    subject_name: format!("科目{i}"),
                    teacher_name: format!("老师{i}"),
                    text: "完整正文".into(),
                    color: Rgb {
                        red: 100,
                        green: 140,
                        blue: 180,
                    },
                    fill_alpha: 0.03,
                })
                .collect(),
        );
        let tree = scene.paint_tree.as_mut().unwrap();
        for node in &mut tree.nodes[..2] {
            node.rect = rect(0., 0., 240., 680.);
            node.clip = node.rect;
        }
        // Homework leaf fill consumes one glass layer; keep its ancestor an
        // opacity-only group within the production two-layer glass budget.
        tree.nodes[1].glass = None;
        tree.nodes[2].rect = scene.cards[0].rect;
        tree.nodes[2].clip = scene.cards[0].rect;
        tree.nodes[2].widget_kind = Some(fc_domain::layout::WidgetKind::Homework);
        assert!(validate(tree, &scene.cards).is_ok());
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        assert_eq!(
            renderer
                .present(&scene, now(), &guard(&gate, scene.generation))
                .unwrap(),
            PresentOutcome::Offscreen
        );
        assert!(renderer.displayed_content(&scene).is_empty());
        assert_eq!(renderer.cards[0].body.pages.len(), 4);
        let first = renderer.collect_content(&scene);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].revision, Revision::new(1));
        assert!(renderer.next_page(ComponentKind::Homework).unwrap());
        assert!(renderer.collect_content(&scene).is_empty()); // Changed page is not rendered yet.
        renderer
            .present(&scene, now(), &guard(&gate, scene.generation))
            .unwrap();
        assert_eq!(
            renderer.collect_content(&scene)[0].revision,
            Revision::new(2)
        );
        assert!(renderer.displayed_content(&scene).is_empty());
        // The actual published clip excludes every text line, despite a nonzero card alpha.
        scene.paint_tree.as_mut().unwrap().nodes[2].clip = rect(20., 20., 180., 10.);
        renderer
            .present(&scene, now(), &guard(&gate, scene.generation))
            .unwrap();
        assert!(renderer.collect_content(&scene).is_empty());
        let tree = scene.paint_tree.as_mut().unwrap();
        tree.nodes[2].clip = scene.cards[0].rect;
        tree.nodes[1].local_opacity = 0.;
        tree.nodes[1].effective_opacity = 0.;
        tree.nodes[2].effective_opacity = 0.;
        renderer
            .present(&scene, now(), &guard(&gate, scene.generation))
            .unwrap();
        assert!(renderer.collect_content(&scene).is_empty());
        renderer.hide();
        assert!(renderer.displayed_content(&scene).is_empty());
        renderer.release_surfaces();
        assert_eq!(renderer.metrics.dib_bytes, 0);
    }
    #[test]
    fn native_homework_title_and_body_share_one_leaf_and_real_pages() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _apartment = Apartment::new().unwrap();
        let g = Graphics::new().unwrap();
        // Text-based rows isolate paging semantics. Homework heading/body share
        // one leaf, rather than counting two blocks as two independent leaves.
        let mut c = sample().cards.remove(0);
        c.kind = ComponentKind::Homework;
        c.rect = rect(0., 0., 400., 1200.);
        c.visible_leaf_limit = 1;
        c.content = CardContent::Homework(
            (1..=4)
                .map(|i| fc_presentation::scene::HomeworkEntry {
                    display_ref: fc_domain::content::ContentDisplayRef {
                        key: fc_domain::content::ContentKey::Homework(
                            fc_domain::content::HomeworkKey {
                                class_id: fc_domain::ids::ClassId::new(1).unwrap(),
                                actual_date: fc_domain::time::LocalDate::new(2026, 11, 3).unwrap(),
                                subject_id: fc_domain::ids::SubjectId::new(1).unwrap(),
                                owner_teacher_id: fc_domain::ids::PrincipalId::new(1).unwrap(),
                            },
                        ),
                        revision: fc_domain::ids::Revision::new(1),
                    },
                    subject_id: SubjectId::new(i).unwrap(),
                    teacher_id: PrincipalId::new(i).unwrap(),
                    subject_name: format!("科目{i}"),
                    teacher_name: format!("老师{i}"),
                    text: "完整正文".into(),
                    color: Rgb {
                        red: 100,
                        green: 140,
                        blue: 180,
                    },
                    fill_alpha: 0.03,
                })
                .collect(),
        );
        let body = prepare_content(&g, &c, false).unwrap();
        assert_eq!(body.blocks.len(), 8);
        assert_eq!(body.pages.len(), 4);
        assert_eq!(body.visible_leaves, vec![1, 1, 1, 1]);
    }
    #[test]
    fn passive_tree_facts_never_aggregate_input_or_route_paging() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_p, gate) = authority();
        for kind in [
            ComponentKind::Clock,
            ComponentKind::Date,
            ComponentKind::Schedule,
            ComponentKind::DateCountdown,
            ComponentKind::Recess,
        ] {
            let mut s = sample();
            s.cards[0].kind = kind;
            // The authoritative tree must describe the same widget as its card.
            // sample() starts as Materials; changing only the card is invalid.
            s.paint_tree.as_mut().unwrap().nodes[2].widget_kind = Some(match kind {
                ComponentKind::Clock => fc_domain::layout::WidgetKind::Clock,
                ComponentKind::Date => fc_domain::layout::WidgetKind::Date,
                ComponentKind::Schedule => fc_domain::layout::WidgetKind::Schedule,
                ComponentKind::DateCountdown => fc_domain::layout::WidgetKind::DateCountdown,
                ComponentKind::Recess => fc_domain::layout::WidgetKind::Recess,
                _ => unreachable!("only passive builtins in this fixture"),
            });
            assert!(validate(s.paint_tree.as_ref().unwrap(), &s.cards).is_ok());
            s.cards[0].content = CardContent::Text("只读事实".into());
            s.cards[0].page = fc_presentation::scene::PageInfo {
                offset: 0,
                shown: 1,
                total: 2,
            };
            let mut renderer = DesktopRenderer::new_hidden().unwrap();
            renderer
                .present(&s, now(), &guard(&gate, s.generation))
                .unwrap();
            assert!(renderer.cards.iter().all(|c| c.input.is_none()));
            assert!(renderer.tree.as_ref().unwrap().groups.iter().all(|g| g
                .input
                .state
                .targets
                .borrow()
                .is_empty()));
            assert!(renderer.take_events().unwrap().is_empty());
            // A changed lesson strip belongs to a new immutable scene generation.
            s.generation = SceneGeneration::new(2);
            s.lesson_control = Some(fc_presentation::scene::LessonControlContent {
                rect: rect(0., 240., 400., 80.),
                caption: "本节临时换课".into(),
                can_change: true,
            });
            renderer
                .present(&s, now(), &guard(&gate, s.generation))
                .unwrap();
            renderer.probe_lesson_control().unwrap();
            assert_eq!(
                renderer.take_events().unwrap(),
                vec![DesktopEvent::LessonManage {
                    generation: s.generation
                }]
            );
        }
    }
    #[test]
    fn static_glass_material_shared_flat_tree_backdrop_preview_and_dynamic_patch() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let foreground = unsafe { GetForegroundWindow() };
        let (_publisher, gate) = authority();
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        let area = rect(0., 0., 320., 180.);
        let pixel = |surface: &Surface, x: usize, y: usize| -> [u8; 4] {
            surface.dib.pixels()[(y * surface.dib.width as usize + x) * 4..][..4]
                .try_into()
                .unwrap()
        };
        let draw = |edge: f32| {
            let surface = headless(area).unwrap();
            let target = renderer.graphics.target(&surface.dib).unwrap();
            unsafe {
                target.BeginDraw();
                target.Clear(Some(&D2D1_COLOR_F::default()));
            }
            backdrop::draw_material(&target, area.width, area.height, 0.03, edge).unwrap();
            unsafe {
                target.EndDraw(None, None).unwrap();
            }
            surface
        };
        let none = draw(0.);
        let half = draw(0.5);
        let full = draw(1.);
        assert_eq!(
            pixel(&half, 160, 90)[3],
            8,
            "centre stays at 3%, independent of reflection"
        );
        assert_eq!(pixel(&none, 80, 1)[3], 8);
        assert!(pixel(&half, 80, 1)[3] > 8);
        assert!(pixel(&full, 80, 1)[3] > pixel(&half, 80, 1)[3]);
        assert_eq!(
            pixel(&half, 230, 1)[3],
            8,
            "upper highlight has a deliberate gap"
        );
        assert!(
            pixel(&half, 80, 1)[0] > pixel(&half, 160, 178)[0],
            "upper arc is brighter than the cool lower arc"
        );
        let mut scene = sample();
        let mut node = scene.paint_tree.as_ref().unwrap().nodes[2].clone();
        node.rect = area;
        node.glass = Some(fc_presentation::scene::PaintGlass {
            surface_alpha: 0.03,
            edge_alpha: 0.5,
        });
        let tree_material = background(&renderer.graphics, &node).unwrap();
        assert_eq!(tree_material.dib.pixels(), half.dib.pixels());
        scene.paint_tree = None;
        scene.cards[0].rect = area;
        scene.cards[0].surface_alpha = 0.03;
        scene.cards[0].edge_alpha = 0.5;
        renderer
            .present(&scene, scene.captured_at, &guard(&gate, scene.generation))
            .unwrap();
        for (x, y) in [(80, 1), (230, 1), (160, 178)] {
            assert_eq!(pixel(&renderer.cards[0].surface, x, y), pixel(&half, x, y));
        }
        if let Some(directory) = std::env::var_os("FC_DESKTOP_CAPTURE_DIR") {
            let path = Path::new(&directory).join("static-glass-material.bmp");
            renderer.probe_capture_bmp_for_area(&path, area).unwrap();
            eprintln!("STATIC_GLASS_SYNTHETIC_BITMAP=static-glass-material.bmp");
        }
        let backdrop =
            Backdrop::new_partitioned(&renderer.class, area, 0.03, 0.5, 1., &[]).unwrap();
        backdrop.fill.verify_native_paint().unwrap();
        backdrop.edge.verify_native_paint().unwrap();
        let patch = headless(area).unwrap();
        let target = renderer.graphics.target(&patch.dib).unwrap();
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F::default()));
        }
        backdrop.draw_patch(&target, area).unwrap();
        unsafe {
            target.EndDraw(None, None).unwrap();
        }
        assert_eq!(patch.dib.pixels(), half.dib.pixels());
        let mut preview = vec![0; 320 * 180 * 4];
        backdrop
            .fill
            .composite_scaled(&mut preview, area, 320, 180)
            .unwrap();
        backdrop
            .edge
            .composite_scaled(&mut preview, area, 320, 180)
            .unwrap();
        for (x, y) in [(80, 1), (230, 1), (160, 178), (160, 90)] {
            let expected = pixel(&half, x, y);
            for (a, b) in preview[(y * 320 + x) * 4..][..4].iter().zip(expected) {
                assert!(
                    a.abs_diff(b) <= 2,
                    "native alpha quantization only: {a} vs {b}"
                );
            }
        }
        drop(target);
        drop(backdrop);
        // Real large recess remains two native region layers plus the original
        // bounded heading/digit DIBs; only the digit patch changes on a tick.
        let mut scene = sample();
        let area = rect(0., 0., 1600., 900.);
        let card = &mut scene.cards[0];
        card.kind = ComponentKind::Recess;
        card.rect = area;
        card.surface_alpha = 0.03;
        card.edge_alpha = 0.5;
        card.content = CardContent::Recess {
            deadline: LocalDateTime::new(
                scene.captured_at.date,
                scene.captured_at.second_of_day() + 120,
            )
            .unwrap(),
            until_next_course: true,
            next_subject: Some("数学".into()),
        };
        node.rect = area;
        node.clip = area;
        node.parent = None;
        node.local_opacity = 1.;
        node.effective_opacity = 1.;
        node.widget_kind = Some(fc_domain::layout::WidgetKind::Recess);
        scene.paint_tree.as_mut().unwrap().nodes = vec![node];
        renderer
            .present(&scene, scene.captured_at, &guard(&gate, scene.generation))
            .unwrap();
        let before = renderer.cards[0].surface.dib.pixels().to_vec();
        let frames = renderer.metrics.drawn_frames;
        let preview = renderer.export_preview_bgra(area, 400, 225).unwrap();
        assert_eq!(preview.bgra.len(), 400 * 225 * 4);
        let now = LocalDateTime::new(
            scene.captured_at.date,
            scene.captured_at.second_of_day() + 1,
        )
        .unwrap();
        renderer
            .present(&scene, now, &guard(&gate, scene.generation))
            .unwrap();
        assert_eq!(renderer.cards[0].surface.dib.pixels(), before);
        assert_eq!(renderer.metrics.drawn_frames, frames + 1);
        assert_eq!(renderer.metrics.backdrop_updates, 0);
        assert_eq!(renderer.metrics.gdi_backdrop_layers, 2);
        assert!(renderer.metrics.dib_bytes <= DIB_BUDGET);
        assert_eq!(renderer.metrics.visible_windows, 0);
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }
}
#[cfg(test)]
mod additional_tests {
    use super::*;
    #[test]
    fn material_visible_rows_and_row_gap_are_actual_native_pagination_constraints() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _apartment = Apartment::new().unwrap();
        let g = Graphics::new().unwrap();
        let mut s = super::super::tests::material_scene(crate::native::local_now().unwrap());
        let c = &mut s.cards[0];
        c.rect.height = 1200.;
        c.visible_leaf_limit = 1;
        if let CardContent::Materials(list) = &mut c.content {
            list.visible_rows = 1;
            list.row_gap_dip = 23;
        }
        let body = prepare_content(&g, c, false).unwrap();
        assert_eq!(body.pages.len(), 5);
        assert_eq!(body.visible_leaves, vec![1; 5]);
        assert!(
            (body.blocks[2].top - body.blocks[1].top - body.blocks[1].height - 23.).abs() < 0.01
        );
        for (i, block) in body.blocks.iter().skip(1).take(5).enumerate() {
            assert!(
                matches!(block.action,Some(InputAction::MaterialOpen{material_id,..}) if material_id.get()==i as u64+1)
            );
        }
        if let CardContent::Materials(list) = &c.content {
            assert_eq!(list.rows.len(), 5);
        } else {
            panic!()
        }
    }
}
#[cfg(test)]
mod recess_tests {
    use super::*;
    #[test]
    fn recess_large_digits_fit_both_formats_and_targets_without_repainting_static_glass() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let foreground = unsafe { GetForegroundWindow() };
        let (_publisher, gate) = super::tests::authority();
        let mut renderer = DesktopRenderer::new_hidden().unwrap();
        let mut generation = 0;
        for tree_mode in [false, true] {
            for (width, height, seconds, until_next_course) in [
                (1076., 1048., 120, true),
                (2996., 2128., 7200, false),
                (280., 180., 7200, true),
            ] {
                generation += 1;
                let mut scene = super::tests::sample();
                scene.generation = SceneGeneration::new(generation);
                let now = scene.captured_at;
                let rect = Rect {
                    x: 16.,
                    y: 16.,
                    width,
                    height,
                };
                let card = &mut scene.cards[0];
                card.kind = ComponentKind::Recess;
                card.rect = rect;
                card.component_alpha = 1.;
                card.surface_alpha = 0.03;
                card.edge_alpha = 0.5;
                card.content = CardContent::Recess {
                    deadline: LocalDateTime::new(now.date, seconds).unwrap(),
                    until_next_course,
                    next_subject: until_next_course
                        .then(|| "长科目名称用于测量与绘制相同的字幕边界".into()),
                };
                let mut node = scene.paint_tree.as_ref().unwrap().nodes[2].clone();
                node.parent = None;
                node.rect = rect;
                node.clip = rect;
                node.local_opacity = 1.;
                node.effective_opacity = 1.;
                node.glass = Some(fc_presentation::scene::PaintGlass {
                    surface_alpha: 0.03,
                    edge_alpha: 0.5,
                });
                node.widget_kind = Some(fc_domain::layout::WidgetKind::Recess);
                scene.paint_tree.as_mut().unwrap().nodes = vec![node];
                if width > 2000. {
                    // Fixed cards, a following control and group scratch must
                    // retain their space before the countdown spends its budget.
                    let template = super::tests::sample();
                    let mut normal = template.cards[0].clone();
                    normal.rect = Rect {
                        x: 3040.,
                        y: 16.,
                        width: 760.,
                        height: 400.,
                    };
                    normal.component_alpha = 0.5;
                    let mut normal_node = template.paint_tree.unwrap().nodes[2].clone();
                    normal_node.key.id = fc_domain::ids::LayoutNodeId::new(4).unwrap();
                    normal_node.parent = None;
                    normal_node.rect = normal.rect;
                    normal_node.clip = normal.rect;
                    normal_node.local_opacity = 0.5;
                    normal_node.effective_opacity = 0.5;
                    normal_node.card_index = Some(1);
                    scene.cards.push(normal);
                    scene.paint_tree.as_mut().unwrap().nodes.push(normal_node);
                    scene.lesson_control = Some(fc_presentation::scene::LessonControlContent {
                        rect: Rect {
                            x: 3040.,
                            y: 440.,
                            width: 560.,
                            height: 48.,
                        },
                        caption: "合成课堂操作".into(),
                        can_change: false,
                    });
                }
                if !tree_mode {
                    scene.paint_tree = None;
                }
                assert_eq!(
                    renderer
                        .present(&scene, now, &super::tests::guard(&gate, scene.generation))
                        .unwrap(),
                    PresentOutcome::Offscreen
                );
                let card = &renderer.cards[0];
                let regions = card.recess_regions.unwrap();
                for surface in [&card.surface, card.dynamic.as_ref().unwrap()] {
                    assert!(surface.rect.x >= rect.x && surface.rect.y >= rect.y);
                    assert!(surface.rect.x + surface.rect.width <= rect.x + rect.width);
                    assert!(surface.rect.y + surface.rect.height <= rect.y + rect.height);
                }
                if width >= 1000. {
                    assert!(regions.short_font > 200. && regions.long_font > 150.);
                }
                for (sample, size) in [
                    ("88:88", regions.short_font),
                    ("88:88:88", regions.long_font),
                ] {
                    let (layout, metrics) = renderer
                        .graphics
                        .recess_layout(sample, regions.digits.width, size)
                        .unwrap();
                    assert_eq!(metrics.lineCount, 1);
                    assert!(metrics.widthIncludingTrailingWhitespace <= regions.digits.width + 0.5);
                    assert!(metrics.height <= regions.digits.height + 0.5);
                    let mut weight = DWRITE_FONT_WEIGHT_NORMAL;
                    let mut family = [0u16; 32];
                    unsafe {
                        layout.GetFontWeight(0, &mut weight, None).unwrap();
                        layout.GetFontFamilyName(0, &mut family, None).unwrap();
                        assert_eq!(layout.GetWordWrapping(), DWRITE_WORD_WRAPPING_NO_WRAP);
                    }
                    assert_eq!(weight, DWRITE_FONT_WEIGHT_BOLD);
                    assert_eq!(
                        String::from_utf16(&family[..family.iter().position(|v| *v == 0).unwrap()])
                            .unwrap(),
                        "Consolas"
                    );
                }
                let heading = renderer
                    .graphics
                    .layout(
                        fc_presentation::scene::recess_target_label(until_next_course),
                        regions.heading.width - 32.,
                        13.,
                        false,
                    )
                    .unwrap();
                let mut metrics = DWRITE_TEXT_METRICS::default();
                unsafe {
                    heading.GetMetrics(&mut metrics).unwrap();
                }
                assert!(metrics.height + 24. <= regions.heading.height + 0.5);
                let static_before = card.surface.dib.pixels().to_vec();
                let digit_before = card.dynamic.as_ref().unwrap().dib.pixels().to_vec();
                let fixed_before: Vec<_> = renderer
                    .cards
                    .iter()
                    .skip(1)
                    .map(|c| c.surface.dib.pixels().to_vec())
                    .collect();
                let text_layouts = renderer.metrics.text_layouts;
                let frames = renderer.metrics.drawn_frames;
                let later = LocalDateTime::new(now.date, 1).unwrap();
                renderer
                    .present(&scene, later, &super::tests::guard(&gate, scene.generation))
                    .unwrap();
                assert_eq!(renderer.cards[0].surface.dib.pixels(), static_before);
                for (card, before) in renderer.cards.iter().skip(1).zip(&fixed_before) {
                    assert_eq!(card.surface.dib.pixels(), before);
                }
                assert_ne!(
                    renderer.cards[0].dynamic.as_ref().unwrap().dib.pixels(),
                    digit_before
                );
                assert_eq!(renderer.metrics.text_layouts, text_layouts);
                assert_eq!(renderer.metrics.drawn_frames, frames + 1);
                assert!(renderer.metrics.dib_bytes <= DIB_BUDGET);
                assert_eq!(renderer.metrics.visible_windows, 0);
            }
        }
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }
    #[test]
    fn four_k_recess_partitions_native_background_holes_and_combines_alpha_once() {
        let _serial = crate::NATIVE_TEST_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_publisher, gate) = super::tests::authority();
        let mut scene = super::tests::sample();
        let rect = Rect {
            x: 0.,
            y: 0.,
            width: 3040.,
            height: 2160.,
        };
        let card = &mut scene.cards[0];
        card.kind = ComponentKind::Recess;
        card.rect = rect;
        card.component_alpha = 0.5;
        card.surface_alpha = 0.03;
        card.edge_alpha = 0.5;
        card.content = CardContent::Recess {
            deadline: LocalDateTime::new(scene.captured_at.date, 120).unwrap(),
            until_next_course: true,
            next_subject: Some("数学".into()),
        };
        let mut node = scene.paint_tree.as_ref().unwrap().nodes[2].clone();
        node.parent = None;
        node.rect = rect;
        node.clip = rect;
        node.local_opacity = 0.5;
        node.effective_opacity = 0.5;
        node.glass = Some(fc_presentation::scene::PaintGlass {
            surface_alpha: 0.03,
            edge_alpha: 0.5,
        });
        node.widget_kind = Some(fc_domain::layout::WidgetKind::Recess);
        scene.paint_tree.as_mut().unwrap().nodes = vec![node];
        let mut r = DesktopRenderer::new_hidden().unwrap();
        r.present(
            &scene,
            scene.captured_at,
            &super::tests::guard(&gate, scene.generation),
        )
        .unwrap();
        assert_eq!(r.metrics.tree_groups, 0);
        assert_eq!(r.metrics.gdi_backdrop_layers, 2);
        assert!(r.metrics.dib_bytes <= DIB_BUDGET);
        let card = &r.cards[0];
        let backdrop = card.backdrop.as_ref().unwrap();
        backdrop.fill.verify_native_paint().unwrap();
        backdrop.edge.verify_native_paint().unwrap();
        for layer in [&backdrop.fill, &backdrop.edge] {
            // SAFETY: exact owned hidden backdrop HWND, owned temporary HRGN,
            // read-only region membership, and synchronous deletion afterwards.
            unsafe {
                let region = CreateRectRgn(0, 0, 0, 0);
                assert!(!region.is_invalid());
                assert_ne!(GetWindowRgn(layer.window.0, region), RGN_ERROR);
                for small in std::iter::once(&card.surface).chain(card.dynamic.iter()) {
                    let x = (small.rect.x + small.rect.width / 2.).round() as i32;
                    let y = (small.rect.y + small.rect.height / 2.).round() as i32;
                    assert!(!PtInRegion(region, x, y).as_bool());
                }
                assert!(DeleteObject(region.into()).as_bool());
            }
        }
        let static_alpha =
            card.surface.dib.pixels()[(35 * card.surface.dib.width as usize + 200) * 4 + 3];
        assert_eq!(static_alpha, 4);
        let dynamic = card.dynamic.as_ref().unwrap();
        assert_eq!(
            dynamic.dib.pixels()[(2 * dynamic.dib.width as usize + 2) * 4 + 3],
            4
        );
        let image = r
            .export_preview_bgra(
                Rect {
                    x: 0.,
                    y: 0.,
                    width: 3840.,
                    height: 2160.,
                },
                960,
                540,
            )
            .unwrap();
        assert_eq!(image.bgra.len(), 960 * 540 * 4);
        assert_eq!(r.metrics.visible_windows, 0);
    }
}
