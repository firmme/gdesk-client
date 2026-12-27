package fun.gblg.udphole;

public final class PickerRequestTest {
    public static void main(String[] args){
        long window=PickerRequest.next(0,false);
        long catalog=PickerRequest.next(window,true);
        if(!PickerRequest.wire(window).equals("1") || !PickerRequest.wire(catalog).equals("9223372036854775810"))throw new AssertionError("wire IDs");
        if(!PickerRequest.matches(catalog,"9223372036854775810") || PickerRequest.matches(catalog,"1"))throw new AssertionError("stale response");
        long next=PickerRequest.next(catalog,false);
        if(next!=3 || PickerRequest.matches(next,PickerRequest.wire(catalog)))throw new AssertionError("back to windows");
        if(PickerRequest.next(Long.MAX_VALUE,false)!=1 || PickerRequest.matches(0,"0") || PickerRequest.matches(catalog,"-1"))throw new AssertionError("wrap and invalid IDs");
        System.out.println("PASS picker unsigned IDs, catalog flag, stale response, cancel and wrap");
    }
}
