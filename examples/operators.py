# Operators: multiplication, division, modulo, bitwise
# masks and shifts, all compiled to shift subroutines and
# single instructions (the PIC16 has no multiply/divide).
#
# Wiring: potentiometer on RA0, four LEDs on RB0-RB3, and a
# USB-to-serial adapter at TTL levels for print (adapter RX
# to RC6, grounds together; never a real RS232 port).
#
# The ADC reading (0..1023) becomes a percentage, printed
# once per half second along
# with the remainder of value % 100. The LED bar fills one
# LED per 25%: bits = percent // 25 (0..4), mask builds
# that many low bits set with (1 << bits) - 1, and each LED
# takes its bit out of the mask with a shift and & 1.
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))
led0 = Pin("RB0", Pin.OUT)
led1 = Pin("RB1", Pin.OUT)
led2 = Pin("RB2", Pin.OUT)
led3 = Pin("RB3", Pin.OUT)

while True:
    value = sensor.read_u16()       # 0..1023
    # Shift down to 0..255 first: value * 100 would pass
    # 65535 and wrap in u16, (value >> 2) * 100 cannot.
    percent = (value >> 2) * 100 // 255   # 0..100
    rest = value % 100
    print("value:", value, "percent:", percent, "rest:", rest)

    bits = percent // 25            # 0..4 LEDs lit
    mask = (1 << bits) - 1          # 0, 1, 3, 7 or 15
    led0.value(mask & 1)
    led1.value((mask >> 1) & 1)
    led2.value((mask >> 2) & 1)
    led3.value((mask >> 3) & 1)

    if 0 < percent < 100:
        # In between: blink the top LED as a heartbeat by
        # toggling its bit in the mask and writing it back.
        mask ^= 0b1000
        led3.value((mask >> 3) & 1)

    time.sleep_ms(500)
