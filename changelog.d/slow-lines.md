### Fixed

- Over a slow or far connection (a VPN, mobile data) the session stays connected. Before, the other computer
  sent more than the line could carry, so everything else had to wait behind the picture, and the iPhone and Mac
  viewers gave up after 6 seconds with "connection lost". Now Glide finds out within a moment what the line
  carries and stays just below that, over UDP and over TCP, in both directions between Mac, Windows and Linux.
  Typing and the pointer stay quick there, and the picture gets as sharp as the line allows. At home it is at
  full quality after about a tenth of a second.
- The iPhone, iPad and Mac viewers no longer say that the connection is lost while the picture still arrives.
- When a viewer connects again over a line that was slow a moment ago, or where UDP didn't work, the other
  computer remembers that and doesn't start with too much again.
