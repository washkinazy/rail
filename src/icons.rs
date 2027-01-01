use anyhow::{Context, Result};
use gtk::{gdk, gio};

pub fn register(display: &gdk::Display) -> Result<()> {
    gio::resources_register_include!("rail.gresource").context("register Rail's bundled icons")?;
    gtk::IconTheme::for_display(display).add_resource_path("/io/github/washkinazy/rail/icons");
    Ok(())
}
