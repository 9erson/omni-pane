//! Opt-in local Contacts AutoFill (#446).
//!
//! Reads the user's local Contacts store through the Contacts framework
//! and maps each contact onto the pure [`AutofillSuggestion`] vocabulary
//! (`omni_core::pdf_forms`). Strictly local: nothing here opens a
//! network connection, nothing writes back to Contacts, and no contact
//! value is ever logged or serialized — the suggestions live in the
//! viewer's in-memory state only and die with the tab.
//!
//! Consent discipline (the ticket's acceptance criterion): macOS's own
//! Contacts permission gate is the hard boundary — `requestAccess` shows
//! the system dialog on first use — but the viewer also requires the
//! Settings toggle (`pdf_contacts_autofill`, default **off**) *and* an
//! explicit per-session in-dialog consent before this module is ever
//! called. Only the user's own card is read.

#[cfg(any(target_os = "macos", test))]
use omni_core::pdf_forms::AutofillKind;
use omni_core::pdf_forms::AutofillSuggestion;

/// Whether a request can still change the authorization state (not yet
/// permanently denied or restricted). Non-macOS builds answer `false`.
#[cfg(target_os = "macos")]
pub(super) fn can_request_authorization() -> bool {
    use objc2_contacts::{CNAuthorizationStatus, CNContactStore, CNEntityType};
    !matches!(
        unsafe { CNContactStore::authorizationStatusForEntityType(CNEntityType::Contacts) },
        CNAuthorizationStatus::Denied | CNAuthorizationStatus::Restricted
    )
}

#[cfg(not(target_os = "macos"))]
pub(super) fn can_request_authorization() -> bool {
    false
}

/// Shared process-wide Contacts store: Apple documents `CNContactStore` as
/// thread-safe, so one instance serves every async authorization request
/// and read without leaking a store per fetch.
#[cfg(target_os = "macos")]
fn shared_store() -> &'static objc2_contacts::CNContactStore {
    use objc2::AnyThread;
    use objc2::rc::Retained;
    use objc2_contacts::CNContactStore;
    use std::sync::OnceLock;

    struct SharedStore(Retained<CNContactStore>);
    // Safety: Apple documents CNContactStore as thread-safe.
    unsafe impl Send for SharedStore {}
    unsafe impl Sync for SharedStore {}

    static STORE: OnceLock<SharedStore> = OnceLock::new();
    &STORE
        .get_or_init(|| SharedStore(unsafe { CNContactStore::init(CNContactStore::alloc()) }))
        .0
}

/// Request Contacts access (showing the system dialog when not yet
/// granted) and read the local contacts once granted, sending the mapped
/// suggestions through `tx`. The completion closure runs on an arbitrary
/// queue; its only side effects are the read-only fetch and the channel
/// send. Denied access yields an honest empty list.
#[cfg(target_os = "macos")]
pub(super) fn fetch_suggestions(
    tx: smol::channel::Sender<Result<Vec<AutofillSuggestion>, String>>,
) {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_contacts::CNEntityType;

    let completion = RcBlock::new(
        move |granted: Bool, _error: *mut objc2_foundation::NSError| {
            let outcome = if granted.as_bool() {
                read_own_card()
            } else {
                Ok(Vec::new())
            };
            let _ = tx.try_send(outcome);
        },
    );
    unsafe {
        shared_store()
            .requestAccessForEntityType_completionHandler(CNEntityType::Contacts, &completion);
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn fetch_suggestions(
    tx: smol::channel::Sender<Result<Vec<AutofillSuggestion>, String>>,
) {
    let _ = tx.try_send(Ok(Vec::new()));
}

/// Read the user's own "Me" card and map it onto suggestions; nobody
/// else's details are ever fetched. No card yields an empty list.
#[cfg(target_os = "macos")]
fn read_own_card() -> Result<Vec<AutofillSuggestion>, String> {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_contacts::{
        CNContactEmailAddressesKey, CNContactFamilyNameKey, CNContactGivenNameKey,
        CNContactOrganizationNameKey, CNContactPhoneNumbersKey, CNContactPostalAddressesKey,
        CNKeyDescriptor,
    };
    use objc2_foundation::{NSArray, NSCopying};

    // Only the properties a suggestion can carry are fetched.
    let keys: [Retained<ProtocolObject<dyn CNKeyDescriptor>>; 6] = unsafe {
        [
            CNContactGivenNameKey,
            CNContactFamilyNameKey,
            CNContactOrganizationNameKey,
            CNContactEmailAddressesKey,
            CNContactPhoneNumbersKey,
            CNContactPostalAddressesKey,
        ]
    }
    .map(|key| ProtocolObject::from_retained(key.copy()));
    let me = unsafe {
        shared_store().unifiedMeContactWithKeysToFetch_error(&NSArray::from_retained_slice(&keys))
    };
    Ok(me.map(|card| map_contact(&card)).unwrap_or_default())
}

/// Map one contact onto the suggestion vocabulary: full name, first
/// email, first phone, and the first postal address's parts.
#[cfg(target_os = "macos")]
fn map_contact(contact: &objc2_contacts::CNContact) -> Vec<AutofillSuggestion> {
    use objc2::rc::Retained;
    use objc2_contacts::CNPostalAddress;
    use objc2_foundation::NSString;

    unsafe {
        let given = contact.givenName().to_string();
        let family = contact.familyName().to_string();
        let mut suggestions = Vec::new();
        let mut name = [given.as_str(), family.as_str()].join(" ");
        name = name.trim().to_owned();
        if name.is_empty() {
            name = contact.organizationName().to_string();
        }
        if !name.is_empty() {
            suggestions.push(AutofillSuggestion {
                kind: AutofillKind::FullName,
                value: name,
            });
        }
        let organization = contact.organizationName().to_string();
        if !organization.is_empty() {
            suggestions.push(AutofillSuggestion {
                kind: AutofillKind::Organization,
                value: organization,
            });
        }
        let emails = contact.emailAddresses();
        if emails.len() > 0 {
            let email: Retained<NSString> = emails.objectAtIndex(0).value();
            let email = email.to_string();
            if !email.is_empty() {
                suggestions.push(AutofillSuggestion {
                    kind: AutofillKind::Email,
                    value: email,
                });
            }
        }
        let phones = contact.phoneNumbers();
        if phones.len() > 0 {
            let phone = phones.objectAtIndex(0).value().stringValue().to_string();
            if !phone.is_empty() {
                suggestions.push(AutofillSuggestion {
                    kind: AutofillKind::Phone,
                    value: phone,
                });
            }
        }
        let postals = contact.postalAddresses();
        if postals.len() > 0 {
            let postal: Retained<CNPostalAddress> = postals.objectAtIndex(0).value();
            for (kind, value) in [
                (AutofillKind::StreetAddress, postal.street().to_string()),
                (AutofillKind::City, postal.city().to_string()),
                (AutofillKind::State, postal.state().to_string()),
                (AutofillKind::Zip, postal.postalCode().to_string()),
            ] {
                if !value.is_empty() {
                    suggestions.push(AutofillSuggestion { kind, value });
                }
            }
        }
        suggestions
    }
}
