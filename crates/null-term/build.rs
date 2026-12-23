//! Gives the Windows program its icon. Does nothing for other systems.

fn main() {
    let resource = "../../packaging/windows/null-term.rc";
    let icons = "../../assets/icons";
    println!("cargo:rerun-if-changed={resource}");
    println!("cargo:rerun-if-changed={icons}/null-term.ico");
    embed_resource::compile(resource, embed_resource::ParamsIncludeDirs([icons]))
        .manifest_required()
        .unwrap();
}
