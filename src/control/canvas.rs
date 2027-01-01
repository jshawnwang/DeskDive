use super::*;

/// One annotate shape with its identity and lifetime. On the wire the
/// geometry keeps its existing externally-tagged form and `id` / `ttl_ms`
/// ride beside it: `{"box": {...}, "id": "a", "ttl_ms": 5000}`. A missing
/// `id` is assigned by the caller (MCP) or the Owner; a missing `ttl_ms`
/// means the shape stays until cleared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnotatedShape {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    #[serde(flatten)]
    pub shape: OverlayShape,
}

impl From<OverlayShape> for AnnotatedShape {
    fn from(shape: OverlayShape) -> Self {
        Self {
            id: None,
            ttl_ms: None,
            shape,
        }
    }
}

impl AnnotatedShape {
    pub fn with_id(shape: OverlayShape, id: impl Into<String>) -> Self {
        Self {
            id: Some(id.into()),
            ttl_ms: None,
            shape,
        }
    }
}

/// Identity and expiry for one retained shape, parallel to
/// `AnnotationLayer::shapes`. Legacy layers may carry no meta at all;
/// those shapes have no id and never expire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeMeta {
    pub id: String,
    pub expires_at: Option<Instant>,
}

impl ShapeMeta {
    pub fn new(id: String, ttl_ms: Option<u64>, now: Instant) -> Self {
        Self {
            id,
            expires_at: ttl_ms.and_then(|ttl| now.checked_add(Duration::from_millis(ttl))),
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|at| at <= now)
    }
}

/// The annotate delta carried by an update: shapes to append plus ids to
/// clear first. Both empty is the legacy clear-all.
pub(super) fn changes(update: &Update) -> Option<(Vec<AnnotatedShape>, Vec<String>)> {
    Some(match update {
        Update::SceneDelta {
            changes, clear_ids, ..
        } => (changes.clone(), clear_ids.clone()),
        Update::Ready(Action::Clear) => (vec![], vec![]),
        Update::Ready(Action::Circle { center, radius_px }) => (
            vec![
                OverlayShape::Circle {
                    center: *center,
                    radius_px: *radius_px,
                }
                .into(),
            ],
            vec![],
        ),
        Update::Ready(Action::Box { bounds }) => {
            (vec![OverlayShape::Box { bounds: *bounds }.into()], vec![])
        }
        Update::Ready(Action::Arrow { from, to }) => (
            vec![
                OverlayShape::Arrow {
                    from: *from,
                    to: *to,
                }
                .into(),
            ],
            vec![],
        ),
        Update::Ready(Action::Label { at, text }) => (
            vec![
                OverlayShape::Label {
                    at: *at,
                    text: text.clone(),
                }
                .into(),
            ],
            vec![],
        ),
        _ => return None,
    })
}

pub(super) fn point(p: NormPoint) -> bool {
    (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationOwner {
    Session,
    Client(crate::host::ClientId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationLifecycle {
    UntilCleared,
    ClearOnHover,
}

/// Retains the canvas reference rectangle across repaint and monitor changes.
/// Legacy scenes have neither a bound ObservationRef nor a topology revision.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationLayer {
    pub owner: AnnotationOwner,
    pub source_observation: Option<crate::desktop::ObservationRef>,
    pub source_bounds: Rect,
    pub topology_revision: Option<u64>,
    pub shapes: Vec<OverlayShape>,
    /// Parallel to `shapes` when present; may be shorter for legacy layers.
    pub meta: Vec<ShapeMeta>,
    pub lifecycle: AnnotationLifecycle,
}

impl AnnotationLayer {
    /// Pad meta so every shape has an entry, assigning `shape-<n>` ids to
    /// shapes that arrived without one. Returns the next free suffix.
    pub fn ensure_meta(&mut self, mut next: u64) -> u64 {
        while self.meta.len() < self.shapes.len() {
            next += 1;
            self.meta.push(ShapeMeta {
                id: format!("shape-{next}"),
                expires_at: None,
            });
        }
        self.meta.truncate(self.shapes.len());
        next
    }

    /// Remove shapes whose TTL has passed. True when anything changed.
    pub fn prune_expired(&mut self, now: Instant) -> bool {
        if self.meta.len() != self.shapes.len() {
            return false;
        }
        let before = self.shapes.len();
        let mut i = 0;
        self.shapes.retain(|_| {
            let keep = !self.meta[i].expired(now);
            i += 1;
            keep
        });
        self.meta.retain(|meta| !meta.expired(now));
        self.shapes.len() != before
    }

    /// Remove the named shapes; unknown ids are ignored. Returns how many
    /// shapes were removed.
    pub fn clear_ids(&mut self, ids: &[String]) -> usize {
        if ids.is_empty() || self.meta.len() != self.shapes.len() {
            return 0;
        }
        let before = self.shapes.len();
        let mut i = 0;
        self.shapes.retain(|_| {
            let keep = !ids.contains(&self.meta[i].id);
            i += 1;
            keep
        });
        self.meta.retain(|meta| !ids.contains(&meta.id));
        before - self.shapes.len()
    }

    pub fn next_expiry(&self) -> Option<Instant> {
        self.meta.iter().filter_map(|meta| meta.expires_at).min()
    }

    pub fn ids(&self) -> Vec<String> {
        self.meta.iter().map(|meta| meta.id.clone()).collect()
    }
}

pub(super) fn append(
    scene: &mut crate::overlay::Scene,
    mut changes: Vec<OverlayShape>,
    frame: &Observation,
) -> Result<(), ControlError> {
    if scene.shapes.is_empty() {
        scene.bounds = frame.bounds;
    } else if scene.bounds != frame.bounds {
        // A scene has one reference rectangle. Preserve each batch's pixel centers
        // when combining annotations from different captures.
        let desktop =
            crate::desktop::CoordinateMapper::new(frame.monitors.clone())?.bounds(None)?;
        rebase(&mut scene.shapes, scene.bounds, desktop)?;
        rebase(&mut changes, frame.bounds, desktop)?;
        scene.bounds = desktop;
    }
    scene.shapes.extend(changes);
    Ok(())
}

fn rebase(shapes: &mut [OverlayShape], source: Rect, target: Rect) -> Result<(), DesktopError> {
    if source == target {
        return Ok(());
    }
    let map = |point: &mut NormPoint| -> Result<(), DesktopError> {
        let (x, y) = point.to_pixel(source)?;
        *point = NormPoint::from_pixel(target, x, y)?;
        Ok(())
    };
    for shape in shapes {
        match shape {
            OverlayShape::Circle { center, .. } => map(center)?,
            OverlayShape::Arrow { from, to } => {
                map(from)?;
                map(to)?;
            }
            OverlayShape::Label { at, .. } => map(at)?,
            OverlayShape::Box { .. } => {} // Already in desktop pixels.
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer() -> AnnotationLayer {
        AnnotationLayer {
            owner: AnnotationOwner::Session,
            source_observation: None,
            source_bounds: Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            topology_revision: Some(1),
            shapes: vec![
                OverlayShape::Box {
                    bounds: Rect {
                        x: 1,
                        y: 1,
                        width: 10,
                        height: 10,
                    },
                },
                OverlayShape::Box {
                    bounds: Rect {
                        x: 20,
                        y: 20,
                        width: 10,
                        height: 10,
                    },
                },
            ],
            meta: vec![
                ShapeMeta {
                    id: "a".into(),
                    expires_at: Some(Instant::now() + Duration::from_millis(50)),
                },
                ShapeMeta {
                    id: "b".into(),
                    expires_at: None,
                },
            ],
            lifecycle: AnnotationLifecycle::UntilCleared,
        }
    }

    #[test]
    fn expired_shapes_disappear_and_the_rest_stay() {
        let mut layer = layer();
        assert!(!layer.prune_expired(Instant::now()));
        assert!(layer.prune_expired(Instant::now() + Duration::from_millis(60)));
        assert_eq!(layer.ids(), vec!["b".to_owned()]);
        assert_eq!(layer.shapes.len(), 1);
    }

    #[test]
    fn clear_by_id_removes_only_the_named_shape() {
        let mut layer = layer();
        assert_eq!(layer.clear_ids(&["a".into(), "missing".into()]), 1);
        assert_eq!(layer.ids(), vec!["b".to_owned()]);
        assert_eq!(layer.clear_ids(&["a".into()]), 0);
    }

    #[test]
    fn annotated_shape_wire_keeps_geometry_and_meta_together() {
        let shape: AnnotatedShape = serde_json::from_value(serde_json::json!({
            "box": {"bounds": {"x": 1, "y": 2, "width": 3, "height": 4}},
            "id": "a",
            "ttl_ms": 5000
        }))
        .unwrap();
        assert_eq!(shape.id.as_deref(), Some("a"));
        assert_eq!(shape.ttl_ms, Some(5000));
        let legacy: AnnotatedShape = serde_json::from_value(serde_json::json!({
            "label": {"at": {"x": 0.5, "y": 0.5}, "text": "here"}
        }))
        .unwrap();
        assert_eq!(legacy.id, None);
        assert_eq!(legacy.ttl_ms, None);
    }
}
