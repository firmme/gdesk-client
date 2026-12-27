package fun.gblg.udphole;

/** Matches the Rust u64 window picker ID. Bit 63 selects the application catalog. */
final class PickerRequest {
    static long next(long previous,boolean catalog){
        long sequence=((previous & Long.MAX_VALUE)+1)&Long.MAX_VALUE;
        if(sequence==0)sequence=1; // zero cancels the wire request
        return catalog?sequence|Long.MIN_VALUE:sequence;
    }
    static String wire(long id){return Long.toUnsignedString(id);}
    static boolean matches(long id,String raw){
        try{return id!=0 && Long.parseUnsignedLong(raw)==id;}
        catch(NumberFormatException ignored){return false;}
    }
}
