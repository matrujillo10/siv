# Public module functions

A matching name and relative source path identify one public function across
the two snapshots. Keep its number of required parameters at or below the
previous count and keep a return annotation if one was present before.
A new function has no previous contract. A removed function is a violation
at the previous declaration. A rename or move also counts as removal.
These checks cover neither parameter order nor annotation compatibility.
