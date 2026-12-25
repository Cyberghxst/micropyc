# Secuencia de 4 LEDs (RB0..RB3) desde una lista de patrones:
# cada número dice qué LED se enciende (1, 2, 4 u 8) y la lista
# se recorre en orden, ida y vuelta. La lista tiene tamaño fijo:
# no hay append(), pero sí se puede cambiar un elemento por índice.
from machine import Pin
import time

led1 = Pin("RB0", Pin.OUT)
led2 = Pin("RB1", Pin.OUT)
led3 = Pin("RB2", Pin.OUT)
led4 = Pin("RB3", Pin.OUT)

patrones = [1, 2, 4, 8, 4, 2]

while True:
    for i in range(len(patrones)):
        patron = patrones[i]
        if patron == 1:
            led1.on()
            led2.off()
            led3.off()
            led4.off()
        elif patron == 2:
            led1.off()
            led2.on()
            led3.off()
            led4.off()
        elif patron == 4:
            led1.off()
            led2.off()
            led3.on()
            led4.off()
        else:
            led1.off()
            led2.off()
            led3.off()
            led4.on()
        time.sleep_ms(200)
