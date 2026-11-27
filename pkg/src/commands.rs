//! Kirin's `pkg:` commands, for whatever runs Kirin with a store: the
//! `kirin` command on the development machine and on the OS, and the
//! builder service.

use crate::store::{Installed, Store};
use crate::Package;
use kirin::Value;
use std::path::Path;

/// The commands, by name.
pub const COMMANDS: &[&str] = &["pkg:plan", "pkg:build", "pkg:install", "pkg:uninstall", "pkg:installed", "pkg:generations", "pkg:rollback", "pkg:store", "pkg:gc"];

fn installed_rows(list: &[Installed]) -> Value {
    Value::List(list.iter().map(|i| Value::Record(vec![("name".into(), Value::Str(i.name.clone())), ("store".into(), Value::Str(i.store_name.clone()))])).collect())
}

/// Run `pkg:` command `name` (piped `input`, `args`) on `store`. `base` is
/// where packages' relative `path` sources are; `say` hears progress.
pub fn run(name: &str, input: Value, args: &[Value], base: &Path, store: &Store, say: &mut dyn FnMut(&str)) -> Result<Value, String> {
    // The package: piped in, or the first argument.
    let (value, rest) = match input {
        Value::Nothing => (args.first().cloned(), args.get(1..).unwrap_or(&[])),
        v => (Some(v), args),
    };
    let pkg = || -> Result<Package, String> { Package::from_value(value.as_ref().ok_or(format!("`{name}` needs a package: {name} $p, or $p | {name}"))?, base) };
    let profile = match rest.first() {
        Some(Value::Str(p)) => p.clone(),
        _ => "default".into(),
    };
    let profile_arg = |i: usize| match args.get(i) {
        Some(Value::Str(p)) => p.clone(),
        _ => "default".into(),
    };
    match name {
        "pkg:plan" => {
            let p = pkg()?;
            let missing: Vec<Value> = p.closure().into_iter().filter(|q| !store.has(q)).map(|q| Value::Str(q.store_name())).collect();
            Ok(Value::Record(vec![
                ("name".into(), Value::Str(p.full_name())),
                ("path".into(), Value::Path(store.path_of(&p).display().to_string())),
                ("built".into(), Value::Bool(missing.is_empty())),
                ("to-build".into(), Value::List(missing)),
                ("derivation".into(), Value::Str(p.derivation())),
            ]))
        }
        "pkg:build" => store.realize(&pkg()?, say).map(|b| Value::Path(b.path.display().to_string())),
        "pkg:install" => {
            let p = pkg()?;
            let n = store.install(&profile, &p, say)?;
            Ok(Value::Str(format!("{} installed in {profile} (generation {n})", p.full_name())))
        }
        "pkg:uninstall" => match args.first() {
            Some(Value::Str(n)) => {
                let profile = profile_arg(1);
                store.uninstall(&profile, n).map(|g| Value::Str(format!("removed {n} from {profile} (generation {g})")))
            }
            _ => Err("`pkg:uninstall` needs the package's name: pkg:uninstall doom".into()),
        },
        "pkg:installed" => store.installed(&profile_arg(0)).map(|l| installed_rows(&l)),
        "pkg:generations" => Ok(Value::List(
            store
                .generations(&profile_arg(0))?
                .into_iter()
                .map(|g| {
                    Value::Record(vec![
                        ("number".into(), Value::Int(g.number as i128)),
                        ("current".into(), Value::Bool(g.current)),
                        ("packages".into(), Value::List(g.packages.into_iter().map(|i| Value::Str(i.name)).collect())),
                    ])
                })
                .collect(),
        )),
        "pkg:rollback" => {
            let profile = profile_arg(0);
            store.rollback(&profile).map(|g| Value::Str(format!("{profile} is at generation {g}")))
        }
        "pkg:store" => Ok(Value::List(store.list()?.into_iter().map(|(n, size)| Value::Record(vec![("name".into(), Value::Str(n)), ("size".into(), Value::Size(size))])).collect())),
        "pkg:gc" => store.collect_garbage().map(|r| Value::List(r.into_iter().map(Value::Str).collect())),
        other => Err(format!("there's no command `{other}`")),
    }
}
