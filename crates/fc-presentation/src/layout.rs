//! Width-first, bounded layout of the selected public/subject trees. A height
//! budget is not a percentage reference: content height stays unknown until its
//! children have been measured. No native handles or renderer caches live here.
use crate::{card_body::CardBodySpec, Rect};
use fc_domain::{ids::LayoutNodeId, layout::*};
use fc_ports::TextMeasure;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneNodeKey {
    pub scope: LayoutScope,
    pub id: LayoutNodeId,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintGlass {
    /// Independent primitive alpha; ancestor/group alpha is applied once by the renderer.
    pub surface_alpha: f32,
    pub edge_alpha: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScenePaintNode {
    pub key: SceneNodeKey,
    pub parent: Option<SceneNodeKey>,
    pub rect: Rect,
    pub clip: Rect,
    pub local_opacity: f32,
    /// For hit testing and diagnostics only, never an additional brush multiplier.
    pub effective_opacity: f32,
    pub glass: Option<PaintGlass>,
    pub card_index: Option<usize>,
    pub widget_kind: Option<WidgetKind>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScenePaintTree {
    /// Parent precedes children. Scoped IDs are stable across geometry changes.
    pub nodes: Vec<ScenePaintNode>,
    /// Explicit canvas frames and their descendants use a clipped manual viewport.
    /// Automatic layout cards retain their complete-content measurement contract.
    pub manual_viewports: Vec<SceneNodeKey>,
    pub public_layout_revision: fc_domain::ids::Revision,
    pub subject_profile: Option<SceneProfileStamp>,
    pub selection_reason: fc_domain::profile::ProfileSelectionReason,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneProfileStamp {
    pub id: fc_domain::ids::ProfileId,
    pub key: fc_domain::profile::SubjectProfileKey,
    pub revision: fc_domain::ids::Revision,
    pub layout_revision: fc_domain::ids::Revision,
}
#[derive(Clone, Debug)]
pub struct WidgetMeasure {
    /// Exact scoped node; matching a component kind alone may alias independent slots.
    pub key: SceneNodeKey,
    pub kind: WidgetKind,
    pub body: CardBodySpec,
    pub font_dip: f32,
    pub opacity: f32,
    pub min_width: f32,
    pub max_width: f32,
    pub min_height: f32,
    pub max_height: f32,
    pub preferred_width: f32,
    pub glass: PaintGlass,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeLayoutError {
    InvalidTree(LayoutError),
    InvalidGeometry,
    InvalidMeasurement,
    OutOfSpace,
    Capacity,
}
impl From<LayoutError> for TreeLayoutError {
    fn from(value: LayoutError) -> Self {
        Self::InvalidTree(value)
    }
}
fn finite_rect(r: Rect) -> bool {
    [r.x, r.y, r.width, r.height, r.x + r.width, r.y + r.height]
        .into_iter()
        .all(f32::is_finite)
        && r.width >= 0.
        && r.height >= 0.
}
fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Rect {
        x,
        y,
        width: (a.x + a.width).min(b.x + b.width).max(x) - x,
        height: (a.y + a.height).min(b.y + b.height).max(y) - y,
    }
}
fn occupied_bounds(nodes: &[ScenePaintNode]) -> Option<Rect> {
    nodes
        .iter()
        // Opacity controls painting/input, not layout occupancy. A transparent
        // card or material background keeps its place when its alpha changes.
        .filter(|n| n.widget_kind.is_some() || n.glass.is_some())
        .map(|n| intersect(n.rect, n.clip))
        .filter(|r| r.width > 0. && r.height > 0.)
        .reduce(|a, b| {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            Rect {
                x,
                y,
                width: (a.x + a.width).max(b.x + b.width) - x,
                height: (a.y + a.height).max(b.y + b.height) - y,
            }
        })
}
#[derive(Clone, Copy)]
struct Ref<'a> {
    tree: &'a LayoutTree,
    id: LayoutNodeId,
}
impl<'a> Ref<'a> {
    fn node(self) -> &'a LayoutNode {
        self.tree.node(self.id).expect("validated tree")
    }
    fn key(self) -> SceneNodeKey {
        SceneNodeKey {
            scope: self.tree.scope,
            id: self.id,
        }
    }
}
struct ChildRefs<'a> {
    tree: &'a LayoutTree,
    subject: Option<Ref<'a>>,
    ids: std::slice::Iter<'a, LayoutNodeId>,
}
impl<'a> Iterator for ChildRefs<'a> {
    type Item = Ref<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(subject) = self.subject.take() {
            return Some(subject);
        }
        for id in &mut self.ids {
            let child = Ref {
                tree: self.tree,
                id: *id,
            };
            if !matches!(child.node().kind, NodeKind::Widget(WidgetKind::Recess)) {
                return Some(child);
            }
        }
        None
    }
}
struct BoxNode<'a> {
    node: Ref<'a>,
    rect: Rect,
    children: Vec<BoxNode<'a>>,
}
struct Solver<'a> {
    subject: Option<&'a LayoutTree>,
    specs: &'a [WidgetMeasure],
    measure: &'a dyn TextMeasure,
}
impl<'a> Solver<'a> {
    fn frame(&self, n: Ref<'a>) -> Option<&'a CanvasFrame> {
        n.tree.canvas_frames.iter().find(|f| f.node_id == n.id)
    }
    fn canvas_parent(&self, n: Ref<'a>) -> bool {
        // A selected subject replaces the outlet's public fallback children;
        // those fallback frames must not be applied to another tree's root.
        if matches!(n.node().kind, NodeKind::Outlet { .. }) && self.subject.is_some() {
            return false;
        }
        n.node()
            .children
            .iter()
            .any(|id| n.tree.canvas_frames.iter().any(|f| f.node_id == *id))
    }
    fn spec(&self, n: Ref<'_>) -> Option<&WidgetMeasure> {
        self.specs
            .iter()
            .find(|s| s.key == n.key() && n.node().kind == NodeKind::Widget(s.kind))
    }
    fn children(&self, n: Ref<'a>) -> ChildRefs<'a> {
        if matches!(n.node().kind, NodeKind::Outlet { .. }) {
            if let Some(tree) = self.subject {
                return ChildRefs {
                    tree,
                    subject: Some(Ref {
                        tree,
                        id: tree.root,
                    }),
                    ids: [].iter(),
                };
            }
        }
        ChildRefs {
            tree: n.tree,
            subject: None,
            ids: n.node().children.iter(),
        }
    }
    fn active(&self, n: Ref<'a>) -> bool {
        match n.node().kind {
            NodeKind::Widget(_) => self.spec(n).is_some(),
            _ => self.children(n).into_iter().any(|c| self.active(c)),
        }
    }
    fn axes(&self, n: Ref<'a>) -> Option<(AxisSize, AxisSize)> {
        match n.node().kind {
            NodeKind::Root { width, height, .. } | NodeKind::Outlet { width, height } => {
                Some((width, height))
            }
            NodeKind::Container(ref c) => Some((c.width, c.height)),
            _ => None,
        }
    }
    fn flow(&self, n: Ref<'a>) -> (Flow, f32, f32) {
        match n.node().kind {
            NodeKind::Root {
                flow, padding, gap, ..
            } => (flow, f32::from(padding), f32::from(gap)),
            NodeKind::Container(ref c) => (c.flow, f32::from(c.padding), f32::from(c.gap)),
            _ => (Flow::Column, 0., 0.),
        }
    }
    fn axis(
        axis: AxisSize,
        parent: Option<f32>,
        intrinsic: f32,
    ) -> Result<(f32, f32, f32), TreeLayoutError> {
        Ok(match axis {
            AxisSize::Fixed(v) => (v as f32, v as f32, v as f32),
            AxisSize::Content {
                min,
                preferred,
                max,
            } => {
                let min = min as f32;
                let max = max as f32;
                (min, (preferred as f32).max(intrinsic).clamp(min, max), max)
            }
            AxisSize::Percent {
                basis_points,
                min,
                max,
            } => {
                let value = (parent.ok_or(TreeLayoutError::InvalidTree(LayoutError::SizeCycle))?
                    * (basis_points as f32 / 10000.))
                    .clamp(min as f32, max as f32);
                (value, value, value)
            }
        })
    }
    fn widths(&self, n: Ref<'a>, available: f32) -> Result<(f32, f32, f32), TreeLayoutError> {
        if let Some(f) = self.frame(n) {
            let width = f32::from(f.width);
            return Ok((width, width, width));
        }
        if self.canvas_parent(n) {
            return Ok((available, available, available));
        }
        if let NodeKind::Widget(_) = n.node().kind {
            let s = self.spec(n).ok_or(TreeLayoutError::InvalidGeometry)?;
            return Ok((
                s.min_width,
                s.preferred_width.clamp(s.min_width, s.max_width),
                s.max_width,
            ));
        }
        let (flow, pad, gap) = self.flow(n);
        let axis = self.axes(n).expect("container").0;
        // A known fixed/percentage parent width is the child's percentage
        // reference, not the outer work area's larger available budget. Content
        // width has no such reference (domain rejects that dependency cycle).
        let child_available = if axis.is_content() {
            available
        } else {
            Self::axis(axis, Some(available), 0.)?.1
        };
        let mut min: f32 = 0.;
        let mut pref: f32 = 0.;
        let mut child_count = 0_usize;
        for c in self.children(n).filter(|c| self.active(*c)) {
            child_count += 1;
            let (a, b, _) = self.widths(c, (child_available - pad * 2.).max(0.))?;
            if flow == Flow::Row {
                min += a;
                pref += b;
            } else {
                min = min.max(a);
                pref = if flow == Flow::Wrap {
                    pref + b
                } else {
                    pref.max(b)
                };
            }
        }
        if flow != Flow::Column {
            let gaps = gap * child_count.saturating_sub(1) as f32;
            if flow == Flow::Row {
                min += gaps;
            }
            pref += gaps;
        }
        min += pad * 2.;
        pref += pad * 2.;
        // The subject root gets its external viewport only after the outlet's
        // width has been allocated. Its percentage is not an intrinsic minimum
        // of the surrounding content-sized public outlet.
        if matches!(n.tree.scope, LayoutScope::Subject(_)) && n.id == n.tree.root {
            if let AxisSize::Percent {
                min: floor, max, ..
            } = axis
            {
                let min = min.max(floor as f32);
                if min > max as f32 {
                    return Err(TreeLayoutError::OutOfSpace);
                }
                return Ok((min, pref.max(min).min(max as f32), max as f32));
            }
        }
        let (a, b, c) = Self::axis(axis, Some(available), pref)?;
        if min > c + 0.01 {
            return Err(TreeLayoutError::OutOfSpace);
        }
        Ok((a.max(min), b.max(min), c))
    }
    fn min_height(&self, n: Ref<'a>) -> f32 {
        if let Some(f) = self.frame(n) {
            return f32::from(f.height);
        }
        if let NodeKind::Widget(_) = n.node().kind {
            return self
                .spec(n)
                .map_or(0., |s| s.min_height.max(s.body.minimum_height()));
        }
        let (flow, pad, gap) = self.flow(n);
        let mut child_count = 0_usize;
        let mut child_height = 0.;
        for c in self.children(n).filter(|c| self.active(*c)) {
            child_count += 1;
            let height = self.min_height(c);
            if flow == Flow::Column {
                child_height += height;
            } else {
                child_height = child_height.max(height);
            }
        }
        let content = child_height + gap * child_count.saturating_sub(1) as f32 + pad * 2.;
        let min = match self.axes(n).expect("container").1 {
            AxisSize::Fixed(v) => v as f32,
            AxisSize::Content { min, .. } | AxisSize::Percent { min, .. } => min as f32,
        };
        content.max(min)
    }
    fn fit_single_content(&self, n: Ref<'a>, width: f32, height: f32) -> Option<BoxNode<'a>> {
        let children = if matches!(n.node().kind, NodeKind::Widget(_)) {
            vec![]
        } else {
            let mut children = self.children(n).filter(|c| self.active(*c));
            let child = children.next()?;
            if children.next().is_some() {
                return None;
            }
            vec![self.fit_single_content(child, width, height)?]
        };
        Some(BoxNode {
            node: n,
            rect: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            children,
        })
    }
    fn layout(
        &self,
        n: Ref<'a>,
        width: f32,
        height_budget: f32,
        parent_height: Option<f32>,
    ) -> Result<BoxNode<'a>, TreeLayoutError> {
        if width <= 0. || height_budget < 0. {
            return Err(TreeLayoutError::OutOfSpace);
        }
        // A single course-content module fills its explicit desktop frame.
        // Old fallback/subject offsets must not crop the card's right/bottom rim.
        if matches!(n.node().kind, NodeKind::Outlet { .. }) && self.frame(n).is_some() {
            if let Some(fitted) = self.fit_single_content(n, width, height_budget) {
                return Ok(fitted);
            }
        }
        // Canvas coordinates are relative to the parent's unpadded rectangle.
        // Frames retain their declared size even when clipped by a smaller parent.
        if self.canvas_parent(n) {
            let mut children = Vec::with_capacity(n.node().children.len());
            for c in self.children(n).filter(|c| self.active(*c)) {
                let f = self.frame(c).expect("validated complete canvas siblings");
                let mut child = self.layout(
                    c,
                    f32::from(f.width),
                    f32::from(f.height),
                    Some(f32::from(f.height)),
                )?;
                child.rect = Rect {
                    x: f32::from(f.x),
                    y: f32::from(f.y),
                    width: f32::from(f.width),
                    height: f32::from(f.height),
                };
                children.push(child);
            }
            return Ok(BoxNode {
                node: n,
                rect: Rect {
                    x: 0.,
                    y: 0.,
                    width,
                    height: height_budget,
                },
                children,
            });
        }
        if let NodeKind::Widget(_) = n.node().kind {
            if self.frame(n).is_some() {
                return Ok(BoxNode {
                    node: n,
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width,
                        height: height_budget,
                    },
                    children: vec![],
                });
            }
            let s = self.spec(n).ok_or(TreeLayoutError::InvalidGeometry)?;
            let min_height = s.min_height.max(s.body.minimum_height());
            if width + 0.01 < s.min_width || height_budget + 0.01 < min_height {
                return Err(TreeLayoutError::OutOfSpace);
            }
            let width = width.min(s.max_width);
            let measured = s
                .body
                .intrinsic_height(width, s.font_dip, self.measure)
                .map_err(|_| TreeLayoutError::InvalidMeasurement)?;
            if !measured.is_finite() || !(0. ..=16_777_216.).contains(&measured) {
                return Err(TreeLayoutError::InvalidMeasurement);
            }
            let height = measured
                .ceil()
                .max(min_height)
                .min(s.max_height)
                .min(height_budget);
            if matches!(
                s.body.dynamic,
                crate::card_body::CardBodyDynamic::Image { .. }
            ) {
                s.body
                    .image_geometry(width, height)
                    .map_err(|_| TreeLayoutError::OutOfSpace)?;
            }
            return Ok(BoxNode {
                node: n,
                rect: Rect {
                    x: 0.,
                    y: 0.,
                    width,
                    height,
                },
                children: vec![],
            });
        }
        let (flow, pad, gap) = self.flow(n);
        let axis = self.axes(n).expect("container").1;
        let (_, preferred, max) = Self::axis(axis, parent_height, 0.)?;
        let known_height = if axis.is_content() {
            None
        } else {
            Some(preferred.min(height_budget))
        };
        let cap = known_height.unwrap_or(height_budget.min(max));
        if width < pad * 2. || cap < pad * 2. {
            return Err(TreeLayoutError::OutOfSpace);
        }
        let inner_w = width - pad * 2.;
        let inner_h = cap - pad * 2.;
        let cs: Vec<_> = self.children(n).filter(|c| self.active(*c)).collect();
        let mut placed = Vec::with_capacity(cs.len());
        let mut used_w: f32 = 0.;
        let mut used_h: f32 = 0.;
        if flow == Flow::Column {
            let content_width = self.axes(n).expect("container").0.is_content();
            for (i, c) in cs.iter().enumerate() {
                let reserve = cs[i + 1..].iter().map(|c| self.min_height(*c)).sum::<f32>()
                    + gap * cs.len().saturating_sub(i + 1) as f32;
                let (min, pref, max) = self.widths(*c, inner_w)?;
                if min > inner_w + 0.01 {
                    return Err(TreeLayoutError::OutOfSpace);
                }
                // Content-width columns respect each child's preferred extent.
                // Explicit-width viewports still stretch auto-sized children;
                // fixed/percent children retain their declared extent.
                let cw = match self.axes(*c) {
                    Some((a, _)) if !a.is_content() => {
                        Self::axis(a, Some(inner_w), pref)?.1.min(inner_w)
                    }
                    _ if content_width => pref.min(inner_w).min(max),
                    _ => inner_w.min(max),
                };
                let mut b = self.layout(
                    *c,
                    cw,
                    inner_h - used_h - reserve,
                    known_height.map(|v| (v - pad * 2.).max(0.)),
                )?;
                b.rect.x = pad;
                b.rect.y = pad + used_h;
                if let NodeKind::Root { anchor, .. } = c.node().kind {
                    if matches!(anchor, Anchor::TopRight | Anchor::BottomRight) {
                        b.rect.x = pad + inner_w - b.rect.width;
                    }
                    if matches!(anchor, Anchor::BottomLeft | Anchor::BottomRight)
                        && known_height.is_some()
                    {
                        b.rect.y = pad + inner_h - b.rect.height;
                    }
                }
                used_h += b.rect.height;
                if i + 1 < cs.len() {
                    used_h += gap;
                }
                used_w = used_w.max(b.rect.width);
                placed.push(b);
            }
        } else {
            // Wrap breaks only at child boundaries. Width is allocated before
            // measuring any line's text; no width/height feedback loop exists.
            let mut start = 0;
            while start < cs.len() {
                let mut end = start;
                let mut minimum = 0.;
                while end < cs.len() {
                    let m = self.widths(cs[end], inner_w)?.0;
                    let next = minimum + if end > start { gap } else { 0. } + m;
                    if next > inner_w + 0.01 {
                        if end == start {
                            return Err(TreeLayoutError::OutOfSpace);
                        }
                        break;
                    }
                    minimum = next;
                    end += 1;
                    if flow == Flow::Row {
                        continue;
                    }
                }
                if flow == Flow::Row && end < cs.len() {
                    return Err(TreeLayoutError::OutOfSpace);
                }
                let bounds: Vec<_> = cs[start..end]
                    .iter()
                    .map(|c| self.widths(*c, inner_w))
                    .collect::<Result<_, _>>()?;
                let free = (inner_w - minimum).max(0.);
                let demand = bounds.iter().map(|(a, b, _)| b - a).sum::<f32>();
                let mut x = 0.;
                let mut line_h: f32 = 0.;
                for (c, (min, pref, _)) in cs[start..end].iter().zip(bounds) {
                    let w = min
                        + if demand > 0. {
                            (pref - min) * (free / demand).min(1.)
                        } else {
                            0.
                        };
                    let mut b = self.layout(
                        *c,
                        w,
                        inner_h - used_h,
                        known_height.map(|v| (v - pad * 2.).max(0.)),
                    )?;
                    b.rect.x = pad + x;
                    b.rect.y = pad + used_h;
                    x += b.rect.width + gap;
                    line_h = line_h.max(b.rect.height);
                    placed.push(b);
                }
                used_w = used_w.max((x - gap).max(0.));
                used_h += line_h;
                start = end;
                if start < cs.len() {
                    used_h += gap;
                }
            }
        }
        let content_h = used_h + pad * 2.;
        let (min, pref, max) = Self::axis(axis, parent_height, content_h)?;
        let height = known_height.unwrap_or(pref.min(height_budget));
        if height + 0.01 < min || content_h > height + 0.01 || height > max + 0.01 {
            return Err(TreeLayoutError::OutOfSpace);
        }
        Ok(BoxNode {
            node: n,
            rect: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            children: placed,
        })
    }
    fn publish(
        &self,
        b: BoxNode<'a>,
        parent: Option<SceneNodeKey>,
        origin: (f32, f32),
        clip: Rect,
        alpha: f32,
        out: &mut Vec<ScenePaintNode>,
    ) {
        let rect = Rect {
            x: origin.0 + b.rect.x,
            y: origin.1 + b.rect.y,
            ..b.rect
        };
        let clip = intersect(rect, clip);
        let (local, glass, widget) = match &b.node.node().kind {
            NodeKind::Container(c) => (
                c.group_opacity_percent as f32 / 100.,
                c.material.map(|m| PaintGlass {
                    surface_alpha: m.surface_percent as f32 / 100.,
                    edge_alpha: m.edge_percent as f32 / 100.,
                }),
                None,
            ),
            NodeKind::Widget(k) => {
                let s = self.spec(b.node).expect("active widget");
                (s.opacity, Some(s.glass), Some(*k))
            }
            _ => (1., None, None),
        };
        let key = b.node.key();
        out.push(ScenePaintNode {
            key,
            parent,
            rect,
            clip,
            local_opacity: local,
            effective_opacity: alpha * local,
            glass,
            card_index: None,
            widget_kind: widget,
        });
        for child in b.children {
            self.publish(child, Some(key), (rect.x, rect.y), clip, alpha * local, out);
        }
    }
}
/// Compose only the selected subject tree inside its public outlet. The caller
/// supplies an already authorized exact profile; no catalog search occurs here.
pub fn compose_layout(
    public: &LayoutTree,
    subject: Option<&LayoutTree>,
    specs: &[WidgetMeasure],
    work: Rect,
    measure: &dyn TextMeasure,
) -> Result<ScenePaintTree, TreeLayoutError> {
    public.validate_composition(subject)?;
    if !finite_rect(work)
        || work.width < 480.
        || work.height < 240.
        || work.width > 16_384.
        || work.height > 16_384.
        || work.x + work.width <= work.x
        || work.y + work.height <= work.y
    {
        return Err(TreeLayoutError::InvalidGeometry);
    }
    let mut kinds = std::collections::HashSet::new();
    for s in specs {
        if !kinds.insert((s.key.scope, s.key.id)) || s.body.validate().is_err() {
            return Err(TreeLayoutError::Capacity);
        }
        if [
            s.font_dip,
            s.opacity,
            s.min_width,
            s.max_width,
            s.min_height,
            s.max_height,
            s.preferred_width,
            s.glass.surface_alpha,
            s.glass.edge_alpha,
        ]
        .into_iter()
        .any(|v| !v.is_finite())
            || !(10. ..=72.).contains(&s.font_dip)
            || !(0. ..=1.).contains(&s.opacity)
            || s.min_width <= 0.
            || s.min_width > s.max_width
            || s.min_height <= 0.
            || s.min_height > s.max_height
            || !(0. ..=1.).contains(&s.glass.surface_alpha)
            || !(0. ..=1.).contains(&s.glass.edge_alpha)
        {
            return Err(TreeLayoutError::InvalidGeometry);
        }
    }
    let solver = Solver {
        subject,
        specs,
        measure,
    };
    let root = Ref {
        tree: public,
        id: public.root,
    };
    let (min, pref, _) = solver.widths(root, work.width)?;
    if min > work.width {
        return Err(TreeLayoutError::OutOfSpace);
    }
    let mut b = solver.layout(root, pref.min(work.width), work.height, Some(work.height))?;
    let anchor = match root.node().kind {
        NodeKind::Root { anchor, .. } => anchor,
        _ => unreachable!(),
    };
    b.rect.x = work.x
        + if matches!(anchor, Anchor::TopRight | Anchor::BottomRight) {
            work.width - b.rect.width
        } else {
            0.
        };
    b.rect.y = work.y
        + if matches!(anchor, Anchor::BottomLeft | Anchor::BottomRight) {
            work.height - b.rect.height
        } else {
            0.
        };
    let root_rect = b.rect;
    let mut nodes = Vec::with_capacity(MAX_LAYOUT_NODES);
    // Keep the measured viewport (including percentage sizing and padding),
    // but anchor the card/background geometry rather than its empty margins.
    // Clip to the desktop only after translation so no content is lost first.
    solver.publish(b, None, (0., 0.), root_rect, 1., &mut nodes);
    let occupied = occupied_bounds(&nodes).unwrap_or(root_rect);
    let dx = if solver.canvas_parent(root) {
        0.
    } else if matches!(anchor, Anchor::TopRight | Anchor::BottomRight) {
        work.x + work.width - occupied.x - occupied.width
    } else {
        work.x - occupied.x
    };
    for n in &mut nodes {
        n.rect.x += dx;
        n.clip.x += dx;
        n.clip = intersect(n.clip, work);
    }
    // Empty viewport space must not consume the reserved recess region.
    let public_rect = occupied_bounds(&nodes).unwrap_or(intersect(root_rect, work));
    if let Some(n) = public
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::Widget(WidgetKind::Recess)))
    {
        if let Some(s) = solver.spec(Ref {
            tree: public,
            id: n.id,
        }) {
            let candidates = [
                Rect {
                    x: work.x,
                    y: work.y,
                    width: (public_rect.x - work.x - 12.).max(0.),
                    height: work.height,
                },
                Rect {
                    x: public_rect.x + public_rect.width + 12.,
                    y: work.y,
                    width: (work.x + work.width - public_rect.x - public_rect.width - 12.).max(0.),
                    height: work.height,
                },
                Rect {
                    x: work.x,
                    y: work.y,
                    width: work.width,
                    height: (public_rect.y - work.y - 12.).max(0.),
                },
                Rect {
                    x: work.x,
                    y: public_rect.y + public_rect.height + 12.,
                    width: work.width,
                    height: (work.y + work.height - public_rect.y - public_rect.height - 12.)
                        .max(0.),
                },
            ];
            if let Some(rect) = candidates
                .into_iter()
                .filter(|r| r.width >= s.min_width.max(200.) && r.height >= s.min_height.max(160.))
                .max_by(|a, b| (a.width * a.height).total_cmp(&(b.width * b.height)))
            {
                // Recess is a reserved sibling region, not clipped to the public
                // root's occupied columns. It still has its exact public node ID.
                nodes.push(ScenePaintNode {
                    key: SceneNodeKey {
                        scope: public.scope,
                        id: n.id,
                    },
                    parent: None,
                    rect,
                    clip: rect,
                    local_opacity: s.opacity,
                    effective_opacity: s.opacity,
                    glass: Some(s.glass),
                    card_index: None,
                    widget_kind: Some(WidgetKind::Recess),
                });
            }
        }
    }
    if nodes.len() > MAX_LAYOUT_NODES {
        return Err(TreeLayoutError::Capacity);
    }
    let mut manual_viewports = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let tree = if node.key.scope == public.scope {
            Some(public)
        } else {
            subject.filter(|tree| tree.scope == node.key.scope)
        };
        if tree.is_some_and(|tree| tree.canvas_frames.iter().any(|f| f.node_id == node.key.id))
            || node
                .parent
                .is_some_and(|parent| manual_viewports.contains(&parent))
        {
            manual_viewports.push(node.key);
        }
    }
    Ok(ScenePaintTree {
        manual_viewports,
        nodes,
        public_layout_revision: Default::default(),
        subject_profile: None,
        selection_reason: fc_domain::profile::ProfileSelectionReason::Public,
    })
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;

#[cfg(test)]
mod image_minimum_regression {
    use super::*;
    use crate::card_body::{card_body_spec, CardBodyDynamic, CardBodySpec};
    use crate::scene::CardContent;
    use fc_domain::desktop::ComponentKind;

    #[test]
    fn column_reserves_image_viewport_after_paginated_text() {
        struct LongText;
        impl TextMeasure for LongText {
            fn height(&self, _: &str, _: f32, _: f32) -> Result<f32, fc_ports::MeasureError> {
                Ok(500.)
            }
        }
        let id = |n| LayoutNodeId::new(n).unwrap();
        let tree = LayoutTree {
            canvas_frames: vec![],
            scope: LayoutScope::Public,
            root: id(1),
            nodes: vec![
                LayoutNode {
                    id: id(1),
                    kind: NodeKind::Root {
                        flow: Flow::Column,
                        padding: 0,
                        gap: 0,
                        anchor: Anchor::TopLeft,
                        width: AxisSize::Fixed(240),
                        height: AxisSize::Fixed(220),
                    },
                    children: vec![id(2)],
                },
                LayoutNode {
                    id: id(2),
                    kind: NodeKind::Outlet {
                        width: AxisSize::Fixed(240),
                        height: AxisSize::Fixed(220),
                    },
                    children: vec![id(3), id(4)],
                },
                LayoutNode {
                    id: id(3),
                    kind: NodeKind::Widget(WidgetKind::SubjectText),
                    children: vec![],
                },
                LayoutNode {
                    id: id(4),
                    kind: NodeKind::Widget(WidgetKind::SubjectImage),
                    children: vec![],
                },
            ],
        };
        let image = CardBodySpec {
            blocks: vec![],
            gap: 8.,
            top_inset: 32.,
            bottom_inset: 12.,
            dynamic: CardBodyDynamic::Image {
                width: 2,
                height: 1,
                pages: 2,
            },
        };
        let specs: Vec<_> = [
            (
                3,
                WidgetKind::SubjectText,
                card_body_spec(
                    ComponentKind::SubjectText,
                    &CardContent::StandaloneText("long paginated text".into()),
                    false,
                    None,
                )
                .unwrap(),
                1200.,
            ),
            (4, WidgetKind::SubjectImage, image.clone(), 112.),
        ]
        .into_iter()
        .map(|(n, kind, body, max_height)| WidgetMeasure {
            key: SceneNodeKey {
                scope: LayoutScope::Public,
                id: id(n),
            },
            kind,
            body,
            font_dip: 22.,
            opacity: 1.,
            min_width: 160.,
            max_width: 240.,
            min_height: 84.,
            max_height,
            preferred_width: 240.,
            glass: PaintGlass {
                surface_alpha: 0.03,
                edge_alpha: 0.5,
            },
        })
        .collect();
        let scene = compose_layout(
            &tree,
            None,
            &specs,
            Rect {
                x: 0.,
                y: 0.,
                width: 480.,
                height: 240.,
            },
            &LongText,
        )
        .unwrap();
        let text = scene
            .nodes
            .iter()
            .find(|node| node.key.id == id(3))
            .unwrap();
        let picture = scene
            .nodes
            .iter()
            .find(|node| node.key.id == id(4))
            .unwrap();
        assert!(text.rect.height < 136.);
        assert!(text.rect.y + text.rect.height <= picture.rect.y);
        assert!(picture.rect.y + picture.rect.height <= 220.);
        assert!(
            image
                .image_geometry(picture.rect.width, picture.rect.height)
                .unwrap()
                .image
                .height
                > 0.
        );
    }
}
