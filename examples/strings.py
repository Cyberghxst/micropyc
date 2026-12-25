# Fixed-size strings: each character is a u8 code in RAM. Here a
# simulated command ("on"/"off") turns an LED on or off by
# comparing the whole string, then a message is walked character
# by character, blinking another LED. Once UART/print exists,
# these same strings can be sent over serial.
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
pilot = Pin("RB1", Pin.OUT)

command = "on "           # simulates a received command
                          # (with a space: same size as "off")
message = "hel" + "lo"    # compile-time concatenation: "hello"
greeting = message + "!"  # a new string, another size: "hello!"

while True:
    if command == "on ":
        led.on()
    elif command == "off":
        led.off()

    # Walk the codes of "hello!": one blink per character, longer
    # if the character is a vowel (the code of 'e'/'o').
    for c in greeting:
        pilot.on()
        if c == ord("e") or c == ord("o"):
            time.sleep_ms(400)
        else:
            time.sleep_ms(150)
        pilot.off()
        time.sleep_ms(150)

    # Toggle the command by reassigning the whole string at the
    # same size ("on " carries a space to match "off").
    if command == "on ":
        command = "off"
    else:
        command = "on "
