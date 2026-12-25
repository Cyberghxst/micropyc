# Wait for the button with a time limit: break when it is pressed,
# continue skips the blink on two rounds, and/or in conditions
# (RB1 needs a pull-down resistor: it reads 1 when pressed)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
button = Pin("RB1", Pin.IN)
alarm = Pin("RB2", Pin.OUT)

# Up to 100 rounds of 50 ms (5 s) waiting for the button. The and
# ignores the first 2 rounds (debounce at startup) and the or
# turns the alarm on halfway through the wait without blinking.
found = 0
for i in range(100):
    if button.value() and i > 2:
        found = 1
        break
    if i == 50 or i == 51:
        alarm.on()
        continue
    led.toggle()
    time.sleep_ms(50)

if found:
    led.on()
    alarm.off()
else:
    led.off()
    alarm.on()
