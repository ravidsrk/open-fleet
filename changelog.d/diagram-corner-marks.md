- **Fifteen concept diagrams lose the leftovers of an old corner logo.** The README and guide images
  showed white or black flecks, or a square of the wrong colour, in the bottom-right corner, and
  `three-layers` had lost the end of its bracket. `replace_corner_whales.js` painted that corner with the
  colour of one sampled pixel. It now fits the background to what surrounds the corner, and takes ids so
  that one render can be redone alone.
