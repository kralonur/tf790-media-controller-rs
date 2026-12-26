# Checking a build on the unit

The tests run on a PC, with a simulated panel. These are the things only the unit can show. It takes
about a quarter of an hour of hands-on time plus an optional soak test. Use a test card **without
`--firmware`**. It leaves the root filesystem intact but can save Wi-Fi, pairing and display settings.

Build the card as in [start here](start-here.md#2-build-the-client-and-write-the-card) and run the
media host from the same version. Take the steps in this order; each one relies on those before it.

| # | Do this | This should happen |
|---|---|---|
| 1 | Boot the unit with the card, on a charger, without the PC's cable | The panel appears, and connects over Wi-Fi a few seconds after the unit has joined the network |
| 2 | Play something with local or inline artwork, or [enable remote covers](configuration.md#host-settings) | The cover may follow the title and artist. Check that the right cover appears and red and blue are not swapped |
| 3 | Skip through ten songs quickly | The last title and its cover stay. Nothing of an earlier title is left on the screen |
| 4 | Drag the seek bar and the volume, lift the finger outside them | They follow the finger, and the PC does what was chosen once |
| 5 | Change the brightness, press the power button twice, then power the unit off and on | Dark and back at the same level. The level is still there after the restart |
| 6 | Pause playback. In Settings → Screensaver, choose **Off** and wait over a minute. Then choose **1 min** and wait again | The player stays visible with Off. At 1 min the clock appears with the PC's time. The first touch wakes it without pressing anything. Restart and check that **1 min** remains selected, then restore your preferred timeout |
| 7 | Stop the media host, then start it again | "The media host on the PC was stopped" at once, and the player a few seconds after the start |
| 8 | Connect the cable and [give the PC its address](device-access.md#the-pc-side), choose USB in the settings, then pull the cable | The panel moves to Wi-Fi within half a minute, and the unit keeps running |
| 9 | Disconnect USB data, keep external power and use a stale Wi-Fi **address** with the right port and pairing on a LAN that allows mDNS | The panel finds the paired PC and the host logs `client authenticated` without another card edit |
| 10 | Open a second player and tap **Switch to**. Open a third and tap **Change player** | The first tap switches directly. The second opens a list with the current player checked. Pick a different player and verify the name changes without starting or pausing playback |
| 11 | Play a track with [timed lyrics](configuration.md#lyrics) and tap the microphone | The current line advances with the track. Tap again to return to the title |
| 12 | Optional: leave it playing for an evening | It still reacts at once |

If something is wrong, power the unit off and look at the card on the PC: `client.log` has the
messages of the panel, `debug1.log` those of the boot. [Symptoms](recovery.md#symptoms-and-what-they-mean)
explains the common ones. A photo of the screen says a lot about anything that is drawn wrongly.

Only after all of this is it worth [writing the firmware](installing.md#c--replace-the-firmware), if
you want that at all. It has its own [check](installing.md#verify).

## After an OTA update

This is separate from the test-card checks. Follow the [update procedure](installing.md#updates-over-usb-or-wi-fi)
on an installed unit. Check for a verified PC backup, touchscreen approval, restart with the card
out, **new** `client authenticated` log entry and the expected UI change. Approval alone does not
prove the write succeeded. If the panel reports a failure, [check the message before removing power](recovery.md#the-in-place-write-honestly).
