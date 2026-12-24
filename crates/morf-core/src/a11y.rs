//! What a control is, for screen readers. The UI names it and the window hands it to the system.

macro_rules! a11y_roles {
    ($($(#[$doc:meta])* $variant:ident = $name:literal $(| $alias:literal)*),* $(,)?) => {
        /// What a control is, for screen readers.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
        #[non_exhaustive]
        pub enum A11yRole { $($(#[$doc])* $variant),* }

        impl A11yRole {
            /// The role's ARIA name.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
            }
            /// The role with this ARIA name.
            #[must_use]
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name $(| $alias)* => Some(Self::$variant),)* _ => None }
            }
        }
    };
}
a11y_roles! {
    #[default]
    Group = "group",
    Button = "button" | "handle",
    Checkbox = "checkbox",
    ComboBox = "combobox",
    Dialog = "dialog",
    Image = "image" | "img",
    Label = "label" | "text",
    Link = "link",
    List = "list",
    ListBox = "listbox",
    ListItem = "listitem",
    Menu = "menu",
    MenuItem = "menuitem",
    MenuItemCheckbox = "menuitemcheckbox",
    Meter = "meter",
    Option = "option",
    ProgressBar = "progressbar",
    Radio = "radio",
    Region = "region",
    Separator = "separator",
    Slider = "slider",
    SpinButton = "spinbutton",
    Status = "status",
    Switch = "switch" | "toggle",
    Tab = "tab",
    TextBox = "textbox",
}
impl From<&str> for A11yRole {
    /// # Panics
    /// In debug builds, when `name` is not a role. Release builds fall back to a group.
    fn from(name: &str) -> Self {
        let role = Self::from_name(name);
        debug_assert!(role.is_some(), "unknown accessibility role {name:?}");
        role.unwrap_or_default()
    }
}
impl PartialEq<&str> for A11yRole {
    fn eq(&self, name: &&str) -> bool {
        Self::from_name(name) == Some(*self)
    }
}
