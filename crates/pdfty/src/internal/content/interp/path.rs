//! Paths as content streams build them.

use crate::internal::content::ops::{Curve, Point, Rectangle, Transform};

// ========================================================================
// Data Structures
// ========================================================================

/// A path in user space: subpaths of lines and cubic curves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    current: Option<Point>,
    elements: Vec<PathElement>,
    subpath_start: Point,
}

/// One step of a path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathElement {
    /// Closes the subpath with a line back to its start.
    Close,
    /// A cubic Bézier curve from the current point.
    CurveTo(Curve),
    /// A straight line from the current point.
    LineTo(Point),
    /// Starts a new subpath.
    MoveTo(Point),
}

// ========================================================================
// Path
// ========================================================================

impl Path {
    /// The path's steps, in order.
    #[must_use]
    pub fn elements(&self) -> &[PathElement] {
        &self.elements
    }

    /// The corners of the box around every point of the path after
    /// `transform`, control points included; `None` for an empty path.
    pub(crate) fn bounds(&self, transform: Transform) -> Option<(Point, Point)> {
        let mut points = self.elements.iter().flat_map(|element| match *element {
            PathElement::Close => Vec::new(),
            PathElement::CurveTo(curve) => vec![curve.control1, curve.control2, curve.end],
            PathElement::LineTo(point) | PathElement::MoveTo(point) => vec![point],
        });
        let first = transform.apply(points.next()?);
        Some(points.fold((first, first), |(low, high), point| {
            let point = transform.apply(point);
            (
                Point { x: low.x.min(point.x), y: low.y.min(point.y) },
                Point { x: high.x.max(point.x), y: high.y.max(point.y) },
            )
        }))
    }

    /// Whether the path has no steps.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn move_to(&mut self, point: Point) {
        self.elements.push(PathElement::MoveTo(point));
        self.current = Some(point);
        self.subpath_start = point;
    }

    /// A segment with no current point starts a subpath at its end, as
    /// other readers do with a missing `m`.
    pub(crate) fn line_to(&mut self, point: Point) {
        if self.current.is_none() {
            self.move_to(point);
            return;
        }
        self.elements.push(PathElement::LineTo(point));
        self.current = Some(point);
    }

    pub(crate) fn curve_to(&mut self, curve: Curve) {
        if self.current.is_none() {
            self.move_to(curve.end);
            return;
        }
        self.elements.push(PathElement::CurveTo(curve));
        self.current = Some(curve.end);
    }

    /// `v`: the first control point is the current point.
    pub(crate) fn curve_from_current(&mut self, control2: Point, end: Point) {
        let control1 = self.current.unwrap_or(control2);
        self.curve_to(Curve { control1, control2, end });
    }

    pub(crate) fn close(&mut self) {
        if self.current.is_some() {
            self.elements.push(PathElement::Close);
            self.current = Some(self.subpath_start);
        }
    }

    /// Appends `other` mapped through `transform`.
    pub(crate) fn append_transformed(&mut self, other: &Self, transform: Transform) {
        for element in &other.elements {
            match *element {
                PathElement::Close => self.close(),
                PathElement::CurveTo(curve) => self.curve_to(Curve {
                    control1: transform.apply(curve.control1),
                    control2: transform.apply(curve.control2),
                    end: transform.apply(curve.end),
                }),
                PathElement::LineTo(point) => self.line_to(transform.apply(point)),
                PathElement::MoveTo(point) => self.move_to(transform.apply(point)),
            }
        }
    }

    /// This path mapped through `transform`.
    pub(crate) fn transformed(&self, transform: Transform) -> Self {
        let mut out = Self::default();
        out.append_transformed(self, transform);
        out
    }

    /// Appends a closed rectangle, counterclockwise from the corner given,
    /// as `re` does.
    pub fn rectangle(&mut self, rect: Rectangle) {
        let Rectangle { height, width, x, y } = rect;
        self.move_to(Point { x, y });
        self.line_to(Point { x: x + width, y });
        self.line_to(Point { x: x + width, y: y + height });
        self.line_to(Point { x, y: y + height });
        self.close();
    }
}
