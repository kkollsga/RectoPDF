//! The walk of a removal's plan (`docs/design/removal.md` §10): the compartment where it lives. **This part holds only the survey it walks**:
//! [`survey_for_removal`] runs every store's survey once, with a pin on every artifact the plan will act on, and [`barrier_pins`] turns those pins
//! into the record's (root position, inode, kind) and its list of volume UUIDs. Nothing here acts, asks or writes; the steps of the walk are added
//! beside it by the parts that follow.

mod survey;

pub use survey::{BarrierPins, Inventoried, PinsRefused, SurveyError, Volume, Where, barrier_pins, survey_for_removal, volumes_of};
