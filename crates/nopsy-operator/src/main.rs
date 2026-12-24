use kube::CustomResourceExt;
use nopsy_operator::crd::NopsyModel;

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("crdgen") => print!("{}", serde_yaml::to_string(&NopsyModel::crd()).expect("crd yaml")),
        _ => {
            eprintln!("usage: nopsy-operator crdgen");
            std::process::exit(2);
        }
    }
}
