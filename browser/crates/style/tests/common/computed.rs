//! Computed values of a page's elements, serialized, for the WPT harnesses.

#![allow(dead_code)]

use super::tree::Tree;
use optimal_style::property::{LONGHANDS, LonghandId, Target, target};
use optimal_style::values::computed::{
    ComputedStyle, Environment, FontMetrics, Input, compute_style, resolved_value,
};
use optimal_style::values::specified::Specified;
use optimal_style::values::{serialize_specified, specified_value};
use optimal_style::{Origin, Source, StyleAttribute, StyleSet, Value};
use optimal_wtf8::Wtf8;

const ENV: Environment = Environment {
    viewport: (800.0, 600.0),
    metrics: FontMetrics::FALLBACK,
};

/// An element's computed values.
pub struct Computed {
    custom: Vec<(String, String)>,
    style: ComputedStyle,
}

impl Computed {
    /// What `getComputedStyle(element).getPropertyValue(name)` gives:
    /// `None` for a shorthand or a property not in the table, the empty
    /// string for a custom property without a value, and a space for one
    /// whose value is empty (css-variables-2: "must serialize ... as a
    /// single space").
    pub fn get(&self, name: &str) -> Option<String> {
        if name.starts_with("--") {
            let v = self.custom.iter().find(|(n, _)| n == name);
            return Some(match v {
                None => String::new(),
                Some((_, v)) if v.is_empty() => " ".into(),
                Some((_, v)) => v.clone(),
            });
        }
        let Some(Target::Longhand(id)) = target(&name.to_ascii_lowercase()) else {
            return None;
        };
        Some(serialize_specified(&resolved_value(id, &self.style)))
    }
}

/// The typed specified value of a declaration.
fn declared(
    set: &StyleSet<'_>,
    attr: Option<&StyleAttribute<'_>>,
    source: Source,
    id: LonghandId,
) -> Option<Specified> {
    let t = Target::Longhand(id);
    match source {
        Source::Rule(d) => specified_value(t, set.values(&set.decls()[d as usize])),
        Source::Attribute(a) => specified_value(t, attr?.values(a as usize)),
    }
}

/// The computed values of every element, in tree order, with `styles` as
/// style sheets and each text of `extra` added to the end of its element's
/// style attribute.
pub fn compute(styles: &[(&str, Origin)], tree: &Tree, extra: &[(usize, String)]) -> Vec<Computed> {
    let mut set = StyleSet::new();
    for (s, o) in styles {
        set.add_sheet(Wtf8::from_str(s), *o);
    }
    let attr_text: Vec<Option<String>> = (0..tree.nodes.len())
        .map(|i| {
            let own = tree.attr(i, "style").map(str::to_string);
            match extra.iter().find(|(e, _)| *e == i) {
                Some((_, x)) => Some(match own {
                    Some(own) => format!("{own};{x}"),
                    None => x.clone(),
                }),
                None => own,
            }
        })
        .collect();
    let attrs: Vec<Option<StyleAttribute<'_>>> = attr_text
        .iter()
        .map(|s| {
            s.as_deref()
                .map(|s| StyleAttribute::parse(Wtf8::from_str(s)))
        })
        .collect();
    set.prepare().with_session(false, |s| {
        let mut specified = Vec::new();
        let mut out: Vec<Computed> = Vec::new();
        #[allow(clippy::needless_range_loop)]
        for i in 0..tree.nodes.len() {
            let initial = optimal_style::Style::initial();
            let parent = tree.nodes[i].parent;
            let st = s.style(
                &tree.el(i),
                i as u32,
                attrs[i].as_ref(),
                parent.map_or(&initial, |p| &specified[p]),
            );
            let values: Vec<Option<Specified>> = (0..LONGHANDS.len())
                .map(|l| match &st.longhands[l] {
                    Value::Declared { source, element } if *element as usize == i => {
                        declared(&set, attrs[i].as_ref(), *source, l as LonghandId)
                    }
                    Value::Substituted { value, element } if *element as usize == i => {
                        let (p, range) = value.parse();
                        specified_value(Target::Longhand(l as LonghandId), p.values(range))
                    }
                    _ => None,
                })
                .collect();
            let input = |l: LonghandId| match (&st.longhands[l as usize], &values[l as usize]) {
                (_, Some(v)) => Input::Value(v),
                (Value::Declared { .. } | Value::Substituted { .. }, None) => Input::Inherit,
                (Value::Initial, _) => Input::Initial,
            };
            let style = compute_style(
                input,
                parent.map(|p| &out[p].style),
                out.first().map(|r| &r.style),
                &ENV,
            );
            out.push(Computed {
                custom: st
                    .custom
                    .iter()
                    .map(|(n, v)| (n.to_string(), v.text().to_string_lossy()))
                    .collect(),
                style,
            });
            specified.push(st);
        }
        out
    })
}
